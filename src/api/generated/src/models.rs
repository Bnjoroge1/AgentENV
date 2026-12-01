#![allow(unused_qualifications)]

use http::HeaderValue;
use validator::Validate;

#[cfg(feature = "server")]
use crate::header;
use crate::{models, types::*};

#[allow(dead_code)]
fn from_validation_error(e: validator::ValidationError) -> validator::ValidationErrors {
    let mut errs = validator::ValidationErrors::new();
    errs.add("na", e);
    errs
}

#[allow(dead_code)]
pub fn check_xss_string(v: &str) -> std::result::Result<(), validator::ValidationError> {
    if ammonia::is_html(v) {
        std::result::Result::Err(validator::ValidationError::new("xss detected"))
    } else {
        std::result::Result::Ok(())
    }
}

#[allow(dead_code)]
pub fn check_xss_vec_string(v: &[String]) -> std::result::Result<(), validator::ValidationError> {
    if v.iter().any(|i| ammonia::is_html(i)) {
        std::result::Result::Err(validator::ValidationError::new("xss detected"))
    } else {
        std::result::Result::Ok(())
    }
}

#[allow(dead_code)]
pub fn check_xss_map_string(
    v: &std::collections::HashMap<String, String>,
) -> std::result::Result<(), validator::ValidationError> {
    if v.keys().any(|k| ammonia::is_html(k)) || v.values().any(|v| ammonia::is_html(v)) {
        std::result::Result::Err(validator::ValidationError::new("xss detected"))
    } else {
        std::result::Result::Ok(())
    }
}

#[allow(dead_code)]
pub fn check_xss_map_nested<T>(
    v: &std::collections::HashMap<String, T>,
) -> std::result::Result<(), validator::ValidationError>
where
    T: validator::Validate,
{
    if v.keys().any(|k| ammonia::is_html(k)) || v.values().any(|v| v.validate().is_err()) {
        std::result::Result::Err(validator::ValidationError::new("xss detected"))
    } else {
        std::result::Result::Ok(())
    }
}

#[allow(dead_code)]
pub fn check_xss_map<T>(
    v: &std::collections::HashMap<String, T>,
) -> std::result::Result<(), validator::ValidationError> {
    if v.keys().any(|k| ammonia::is_html(k)) {
        std::result::Result::Err(validator::ValidationError::new("xss detected"))
    } else {
        std::result::Result::Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NodesGetQueryParams {
    /// Identifier of the cluster
    #[serde(rename = "clusterID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<uuid::Uuid>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NodesNodeIdGetPathParams {
    pub node_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NodesNodeIdGetQueryParams {
    /// Identifier of the cluster
    #[serde(rename = "clusterID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<uuid::Uuid>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct DrivesDriveIdDeletePathParams {
    pub drive_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct DrivesDriveIdGetPathParams {
    pub drive_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesColdPostQueryParams {
    /// Opt in to an asynchronous operation. With `async=true` the request returns `202` with the sandbox id as soon as the work is accepted, the work runs on the node whatever becomes of the connection, and its stage, layer byte counts and outcome are reported in the `operation` of `GET /sandboxes/{sandboxID}`. `DELETE /sandboxes/{sandboxID}` cancels it. Without the flag the request blocks until the sandbox is up, as before. A request that has nothing to wait for (a connect to a sandbox that is already running) answers as it always did.
    #[serde(rename = "async")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesGetQueryParams {
    /// Metadata query used to filter the sandboxes (e.g. \"user=abc&app=prod\"). Each key and values must be URL encoded.
    #[serde(rename = "metadata")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesMetricsGetQueryParams {
    /// Comma-separated sandbox IDs.
    #[serde(rename = "sandbox_ids")]
    #[validate(length(max = 100))]
    pub sandbox_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesPostQueryParams {
    /// Opt in to an asynchronous operation. With `async=true` the request returns `202` with the sandbox id as soon as the work is accepted, the work runs on the node whatever becomes of the connection, and its stage, layer byte counts and outcome are reported in the `operation` of `GET /sandboxes/{sandboxID}`. `DELETE /sandboxes/{sandboxID}` cancels it. Without the flag the request blocks until the sandbox is up, as before. A request that has nothing to wait for (a connect to a sandbox that is already running) answers as it always did.
    #[serde(rename = "async")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdConnectPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdConnectPostQueryParams {
    /// Opt in to an asynchronous operation. With `async=true` the request returns `202` with the sandbox id as soon as the work is accepted, the work runs on the node whatever becomes of the connection, and its stage, layer byte counts and outcome are reported in the `operation` of `GET /sandboxes/{sandboxID}`. `DELETE /sandboxes/{sandboxID}` cancels it. Without the flag the request blocks until the sandbox is up, as before. A request that has nothing to wait for (a connect to a sandbox that is already running) answers as it always did.
    #[serde(rename = "async")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdCustomExtensionParamsGetPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdCustomExtensionParamsPatchPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdDeletePathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdDeleteQueryParams {
    /// Whether exclusive volume uppers are committed or discarded.
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "volumes")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volumes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdForkPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdGetPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdMetadataPatchPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdMetricsGetPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdMetricsGetQueryParams {
    /// Unix timestamp in seconds, inclusive.
    #[serde(rename = "start")]
    #[validate(range(min = 0u64))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    /// Unix timestamp in seconds, inclusive.
    #[serde(rename = "end")]
    #[validate(range(min = 0u64))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdNetworkPutPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdPausePostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdRefreshesPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdResumePostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdResumePostQueryParams {
    /// Opt in to an asynchronous operation. With `async=true` the request returns `202` with the sandbox id as soon as the work is accepted, the work runs on the node whatever becomes of the connection, and its stage, layer byte counts and outcome are reported in the `operation` of `GET /sandboxes/{sandboxID}`. `DELETE /sandboxes/{sandboxID}` cancels it. Without the flag the request blocks until the sandbox is up, as before. A request that has nothing to wait for (a connect to a sandbox that is already running) answers as it always did.
    #[serde(rename = "async")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdSnapshotsPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdSnapshotsPostQueryParams {
    /// Opt in to an asynchronous snapshot publication. With `async=true` the request returns `201` with the snapshot record in `publishing` as soon as the capture is recorded, while the layers upload in the background; poll `GET /snapshots/{snapshotID}` until `status` is `ready` or `failed`. Without the flag the request blocks until the publication commits, and the alias is bound only then, so the snapshot it returns can be started immediately.
    #[serde(rename = "async")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdTimeoutPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesSandboxIdUsageGetPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesUsageGetQueryParams {
    /// Comma-separated sandbox IDs.
    #[serde(rename = "sandbox_ids")]
    #[validate(length(max = 256))]
    pub sandbox_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2SandboxesGetQueryParams {
    /// Metadata query used to filter the sandboxes (e.g. \"user=abc&app=prod\"). Each key and values must be URL encoded.
    #[serde(rename = "metadata")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
    /// Filter sandboxes by one or more states
    #[serde(rename = "state")]
    #[serde(default)]
    pub state: Vec<models::SandboxState>,
    /// Sort direction by sandbox start time. Defaults to desc (newest first).
    #[serde(rename = "order")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<models::OrderDirection>,
    /// Return sandboxes started at or after this timestamp.
    #[serde(rename = "startedAfter")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_after: Option<chrono::DateTime<chrono::Utc>>,
    /// Filter sandboxes by a template ID or alias.
    #[serde(rename = "template")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Cursor to start the list from
    #[serde(rename = "nextToken")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_token: Option<String>,
    /// Maximum number of items to return per page
    #[serde(rename = "limit")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2SandboxesSandboxIdConnectPostPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2SandboxesSandboxIdLogsGetPathParams {
    pub sandbox_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2SandboxesSandboxIdLogsGetQueryParams {
    /// Starting timestamp of the logs that should be returned in milliseconds
    #[serde(rename = "cursor")]
    #[validate(range(min = 0u64))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    /// Maximum number of logs that should be returned
    #[serde(rename = "limit")]
    #[validate(range(min = 0u32, max = 1000u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Direction of the logs that should be returned
    #[serde(rename = "direction")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<models::LogsDirection>,
    /// Minimum log level to return. Logs below this level are excluded
    #[serde(rename = "level")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<models::LogLevel>,
    /// Case-sensitive substring match on log message content
    #[serde(rename = "search")]
    #[validate(length(max = 256))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SnapshotsGetQueryParams {
    #[serde(rename = "sandboxID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<String>,
    /// Filter snapshots by name or ID, optionally tag-qualified (e.g. \"my-snapshot\", \"my-team/my-snapshot\" or \"my-snapshot:v1\").
    #[serde(rename = "name")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Maximum number of items to return per page
    #[serde(rename = "limit")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Cursor to start the list from
    #[serde(rename = "nextToken")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SnapshotsSnapshotIdDeletePathParams {
    pub snapshot_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SnapshotsSnapshotIdGetPathParams {
    pub snapshot_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesAliasesAliasGetPathParams {
    pub alias: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesGetQueryParams {
    #[serde(rename = "teamID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdBuilderDeletePathParams {
    pub template_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdBuilderPutPathParams {
    pub template_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdLogsGetPathParams {
    pub template_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdLogsGetQueryParams {
    /// Inclusive starting timestamp in milliseconds
    #[serde(rename = "cursor")]
    #[validate(range(min = 0u64, max = 9223372036854775807u64))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(rename = "limit")]
    #[validate(range(min = 0u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(rename = "level")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<models::LogLevel>,
    #[serde(rename = "direction")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<models::LogsDirection>,
    /// Source of the logs that should be returned from
    #[serde(rename = "source")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<models::LogsSource>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdStatusGetPathParams {
    pub template_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdBuildsBuildIdStatusGetQueryParams {
    /// Index of the starting log after level filtering
    #[serde(rename = "logsOffset")]
    #[validate(range(min = 0u32, max = 2147483647u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logs_offset: Option<u32>,
    #[serde(rename = "limit")]
    #[validate(range(min = 0u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(rename = "level")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<models::LogLevel>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdDeletePathParams {
    pub template_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdGetPathParams {
    pub template_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdGetQueryParams {
    /// Cursor to start the list from
    #[serde(rename = "nextToken")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_token: Option<String>,
    /// Maximum number of items to return per page
    #[serde(rename = "limit")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplatesTemplateIdRebuildPostPathParams {
    pub template_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2TemplatesGetQueryParams {
    #[serde(rename = "teamID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// Cursor to start the list from
    #[serde(rename = "nextToken")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_token: Option<String>,
    /// Maximum number of items to return per page
    #[serde(rename = "limit")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct V2TemplatesTemplateIdBuildsBuildIdPostPathParams {
    pub template_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumesGetQueryParams {
    /// Cursor to start the list from
    #[serde(rename = "nextToken")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_token: Option<String>,
    /// Maximum number of items to return per page
    #[serde(rename = "limit")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumesVolumeIdCompactPostPathParams {
    pub volume_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumesVolumeIdDeletePathParams {
    pub volume_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumesVolumeIdGetPathParams {
    pub volume_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumesVolumeIdPromotePostPathParams {
    pub volume_id: String,
}

/// Block drive to attach when starting a sandbox. Attached drives are sandbox launch inputs. Image-drive state is captured when a sandbox is snapshotted. Managed drives (`source.driveID`) are host devices owned by AgentENV and are never inherited by a snapshot or fork. Snapshot and fork of a sandbox with a managed attachment are refused; pause and resume keep the attachment and its reservation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct AttachedDrive {
    /// Identifier used for the attached Firecracker drive. Must be non-empty, unique per sandbox, and must not contain \"/\". For a managed source (`source.driveID`), this must equal the managed drive UUID.
    #[serde(rename = "driveID")]
    #[validate(custom(function = "check_xss_string"))]
    pub drive_id: String,

    /// Whether the attached drive should be mounted read-only. Defaults to true. Read-only managed attachments require an encrypted drive: AgentENV enforces read-only on the host through LUKS `--readonly`, so an unencrypted drive with `readOnly: true` is rejected with 400 rather than mounted writable.
    #[serde(rename = "readOnly")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,

    /// Absolute guest mount path. Defaults to `/mnt/{driveID}`. Must not be `/`, contain `..`, spaces, commas, or colons, and must not be under reserved paths such as `/proc`, `/sys`, `/dev`, `/run`, `/agentenv`, or `/opt/agentenv`.
    #[serde(rename = "mountPath")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_path: Option<String>,

    /// Optional sub-directory inside the drive to expose at `mountPath`, matching Kubernetes `volumeMounts.subPath`. When set, only the named sub-directory of the drive is visible at `mountPath` inside the guest. Must be a relative path, must not be empty, must not contain `..`, spaces, commas, or colons, and must not start with `/`.
    #[serde(rename = "subPath")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_path: Option<String>,

    /// Optional target virtual size for an `image` (OverlayBD) source. Rejected with 400 for managed drives: their size is chosen by POST /drives and cannot be resized at attach time.
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_size_mb: Option<u32>,

    #[serde(rename = "source")]
    pub source: Nullable<models::AttachedDriveSource>,
}

impl AttachedDrive {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(drive_id: String, source: Nullable<models::AttachedDriveSource>) -> AttachedDrive {
        AttachedDrive {
            drive_id,
            read_only: Some(true),
            mount_path: None,
            sub_path: None,
            disk_size_mb: None,
            source,
        }
    }
}

/// Converts the AttachedDrive value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for AttachedDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("driveID".to_string()),
            Some(self.drive_id.to_string()),
            self.read_only
                .as_ref()
                .map(|read_only| ["readOnly".to_string(), read_only.to_string()].join(",")),
            self.mount_path
                .as_ref()
                .map(|mount_path| ["mountPath".to_string(), mount_path.to_string()].join(",")),
            self.sub_path
                .as_ref()
                .map(|sub_path| ["subPath".to_string(), sub_path.to_string()].join(",")),
            self.disk_size_mb
                .as_ref()
                .map(|disk_size_mb| ["diskSizeMB".to_string(), disk_size_mb.to_string()].join(",")),
            // Skipping source in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a AttachedDrive value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for AttachedDrive {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub drive_id: Vec<String>,
            pub read_only: Vec<bool>,
            pub mount_path: Vec<String>,
            pub sub_path: Vec<String>,
            pub disk_size_mb: Vec<u32>,
            pub source: Vec<models::AttachedDriveSource>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing AttachedDrive".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "driveID" => intermediate_rep.drive_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "readOnly" => intermediate_rep.read_only.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "mountPath" => intermediate_rep.mount_path.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "subPath" => intermediate_rep.sub_path.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "source" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in AttachedDrive"
                            .to_string(),
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing AttachedDrive".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(AttachedDrive {
            drive_id: intermediate_rep
                .drive_id
                .into_iter()
                .next()
                .ok_or_else(|| "driveID missing in AttachedDrive".to_string())?,
            read_only: intermediate_rep.read_only.into_iter().next(),
            mount_path: intermediate_rep.mount_path.into_iter().next(),
            sub_path: intermediate_rep.sub_path.into_iter().next(),
            disk_size_mb: intermediate_rep.disk_size_mb.into_iter().next(),
            source: std::result::Result::Err(
                "Nullable types not supported in AttachedDrive".to_string(),
            )?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<AttachedDrive> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<AttachedDrive>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<AttachedDrive>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for AttachedDrive - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<AttachedDrive> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <AttachedDrive as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into AttachedDrive - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Source for a sandbox attached drive. Exactly one of `image` or `driveID` must be provided. `driveID` references a managed drive created through POST /drives and is attached exclusively for the lifetime of the sandbox; `image` keeps the pre-existing OverlayBD image-drive behavior.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct AttachedDriveSource {
    /// OCI image reference to resolve into an OverlayBD drive.
    #[serde(rename = "image")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,

    /// UUID of a managed drive created through POST /drives. The drive is reserved during sandbox start and released when the sandbox is deleted, times out, or fails to start. Attachment is exclusive.
    #[serde(rename = "driveID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drive_id: Option<String>,
}

impl AttachedDriveSource {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> AttachedDriveSource {
        AttachedDriveSource {
            image: None,
            drive_id: None,
        }
    }
}

/// Converts the AttachedDriveSource value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for AttachedDriveSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.image
                .as_ref()
                .map(|image| ["image".to_string(), image.to_string()].join(",")),
            self.drive_id
                .as_ref()
                .map(|drive_id| ["driveID".to_string(), drive_id.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a AttachedDriveSource value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for AttachedDriveSource {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub image: Vec<String>,
            pub drive_id: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing AttachedDriveSource".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "image" => intermediate_rep.image.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "driveID" => intermediate_rep.drive_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing AttachedDriveSource".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(AttachedDriveSource {
            image: intermediate_rep.image.into_iter().next(),
            drive_id: intermediate_rep.drive_id.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<AttachedDriveSource> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<AttachedDriveSource>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<AttachedDriveSource>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for AttachedDriveSource - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<AttachedDriveSource> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <AttachedDriveSource as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into AttachedDriveSource - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct AwsRegistry {
    /// Type of registry authentication
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(default = "AwsRegistry::_name_for_r_type")]
    #[serde(serialize_with = "AwsRegistry::_serialize_r_type")]
    #[serde(rename = "type")]
    #[validate(custom(function = "check_xss_string"))]
    pub r_type: String,

    /// AWS Access Key ID for ECR authentication
    #[serde(rename = "awsAccessKeyId")]
    #[validate(custom(function = "check_xss_string"))]
    pub aws_access_key_id: String,

    /// AWS Secret Access Key for ECR authentication
    #[serde(rename = "awsSecretAccessKey")]
    #[validate(custom(function = "check_xss_string"))]
    pub aws_secret_access_key: String,

    /// AWS Region where the ECR registry is located
    #[serde(rename = "awsRegion")]
    #[validate(custom(function = "check_xss_string"))]
    pub aws_region: String,
}

impl AwsRegistry {
    fn _name_for_r_type() -> String {
        String::from("aws")
    }

    fn _serialize_r_type<S>(_: &String, s: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        s.serialize_str(&Self::_name_for_r_type())
    }
}

impl AwsRegistry {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        aws_access_key_id: String,
        aws_secret_access_key: String,
        aws_region: String,
    ) -> AwsRegistry {
        AwsRegistry {
            r_type: Self::_name_for_r_type(),
            aws_access_key_id,
            aws_secret_access_key,
            aws_region,
        }
    }
}

/// Converts the AwsRegistry value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for AwsRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("type".to_string()),
            Some(self.r_type.to_string()),
            Some("awsAccessKeyId".to_string()),
            Some(self.aws_access_key_id.to_string()),
            Some("awsSecretAccessKey".to_string()),
            Some(self.aws_secret_access_key.to_string()),
            Some("awsRegion".to_string()),
            Some(self.aws_region.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a AwsRegistry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for AwsRegistry {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub r_type: Vec<String>,
            pub aws_access_key_id: Vec<String>,
            pub aws_secret_access_key: Vec<String>,
            pub aws_region: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing AwsRegistry".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "type" => intermediate_rep.r_type.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "awsAccessKeyId" => intermediate_rep.aws_access_key_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "awsSecretAccessKey" => intermediate_rep.aws_secret_access_key.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "awsRegion" => intermediate_rep.aws_region.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing AwsRegistry".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(AwsRegistry {
            r_type: intermediate_rep
                .r_type
                .into_iter()
                .next()
                .ok_or_else(|| "type missing in AwsRegistry".to_string())?,
            aws_access_key_id: intermediate_rep
                .aws_access_key_id
                .into_iter()
                .next()
                .ok_or_else(|| "awsAccessKeyId missing in AwsRegistry".to_string())?,
            aws_secret_access_key: intermediate_rep
                .aws_secret_access_key
                .into_iter()
                .next()
                .ok_or_else(|| "awsSecretAccessKey missing in AwsRegistry".to_string())?,
            aws_region: intermediate_rep
                .aws_region
                .into_iter()
                .next()
                .ok_or_else(|| "awsRegion missing in AwsRegistry".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<AwsRegistry> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<AwsRegistry>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<AwsRegistry>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for AwsRegistry - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<AwsRegistry> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <AwsRegistry as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into AwsRegistry - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct BuildLogEntry {
    /// Timestamp of the log entry
    #[serde(rename = "timestamp")]
    pub timestamp: chrono::DateTime<chrono::Utc>,

    /// Log message content
    #[serde(rename = "message")]
    #[validate(custom(function = "check_xss_string"))]
    pub message: String,

    #[serde(rename = "level")]
    #[validate(nested)]
    pub level: models::LogLevel,

    /// Step in the build process related to the log entry
    #[serde(rename = "step")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

impl BuildLogEntry {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        timestamp: chrono::DateTime<chrono::Utc>,
        message: String,
        level: models::LogLevel,
    ) -> BuildLogEntry {
        BuildLogEntry {
            timestamp,
            message,
            level,
            step: None,
        }
    }
}

/// Converts the BuildLogEntry value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for BuildLogEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping timestamp in query parameter serialization
            Some("message".to_string()),
            Some(self.message.to_string()),
            // Skipping level in query parameter serialization
            self.step
                .as_ref()
                .map(|step| ["step".to_string(), step.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a BuildLogEntry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for BuildLogEntry {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timestamp: Vec<chrono::DateTime<chrono::Utc>>,
            pub message: Vec<String>,
            pub level: Vec<models::LogLevel>,
            pub step: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing BuildLogEntry".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timestamp" => intermediate_rep.timestamp.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "message" => intermediate_rep.message.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "level" => intermediate_rep.level.push(
                        <models::LogLevel as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "step" => intermediate_rep.step.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing BuildLogEntry".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(BuildLogEntry {
            timestamp: intermediate_rep
                .timestamp
                .into_iter()
                .next()
                .ok_or_else(|| "timestamp missing in BuildLogEntry".to_string())?,
            message: intermediate_rep
                .message
                .into_iter()
                .next()
                .ok_or_else(|| "message missing in BuildLogEntry".to_string())?,
            level: intermediate_rep
                .level
                .into_iter()
                .next()
                .ok_or_else(|| "level missing in BuildLogEntry".to_string())?,
            step: intermediate_rep.step.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<BuildLogEntry> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<BuildLogEntry>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<BuildLogEntry>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for BuildLogEntry - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<BuildLogEntry> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <BuildLogEntry as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into BuildLogEntry - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct BuildStatusReason {
    /// Message with the status reason, currently reporting only for error status
    #[serde(rename = "message")]
    #[validate(custom(function = "check_xss_string"))]
    pub message: String,

    /// Step that failed
    #[serde(rename = "step")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,

    /// Log entries related to the status reason
    #[serde(rename = "logEntries")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_entries: Option<Vec<models::BuildLogEntry>>,
}

impl BuildStatusReason {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(message: String) -> BuildStatusReason {
        BuildStatusReason {
            message,
            step: None,
            log_entries: None,
        }
    }
}

/// Converts the BuildStatusReason value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for BuildStatusReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("message".to_string()),
            Some(self.message.to_string()),
            self.step
                .as_ref()
                .map(|step| ["step".to_string(), step.to_string()].join(",")),
            // Skipping logEntries in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a BuildStatusReason value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for BuildStatusReason {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub message: Vec<String>,
            pub step: Vec<String>,
            pub log_entries: Vec<Vec<models::BuildLogEntry>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing BuildStatusReason".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "message" => intermediate_rep.message.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "step" => intermediate_rep.step.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "logEntries" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in BuildStatusReason"
                            .to_string(),
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing BuildStatusReason".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(BuildStatusReason {
            message: intermediate_rep
                .message
                .into_iter()
                .next()
                .ok_or_else(|| "message missing in BuildStatusReason".to_string())?,
            step: intermediate_rep.step.into_iter().next(),
            log_entries: intermediate_rep.log_entries.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<BuildStatusReason> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<BuildStatusReason>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<BuildStatusReason>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for BuildStatusReason - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<BuildStatusReason> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <BuildStatusReason as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into BuildStatusReason - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct ConnectSandbox {
    /// Timeout in seconds from the current time after which the sandbox should expire
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    pub timeout: u32,

    /// Volumes to attach when this connect resumes a paused sandbox. Same semantics as ResumedSandbox.volumeMounts; ignored when the sandbox is already running except for exact-match idempotency checks.
    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,
}

impl ConnectSandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(timeout: u32) -> ConnectSandbox {
        ConnectSandbox {
            timeout,
            volume_mounts: None,
        }
    }
}

/// Converts the ConnectSandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for ConnectSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("timeout".to_string()),
            Some(self.timeout.to_string()),
            // Skipping volumeMounts in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a ConnectSandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for ConnectSandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timeout: Vec<u32>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing ConnectSandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in ConnectSandbox"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing ConnectSandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(ConnectSandbox {
            timeout: intermediate_rep
                .timeout
                .into_iter()
                .next()
                .ok_or_else(|| "timeout missing in ConnectSandbox".to_string())?,
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<ConnectSandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<ConnectSandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<ConnectSandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for ConnectSandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<ConnectSandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <ConnectSandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into ConnectSandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct ConnectSandboxV2 {
    /// Timeout in seconds from the current time after which the sandbox should expire
    #[serde(rename = "timeout")]
    #[validate(range(min = 1u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
}

impl ConnectSandboxV2 {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> ConnectSandboxV2 {
        ConnectSandboxV2 { timeout: Some(300) }
    }
}

/// Converts the ConnectSandboxV2 value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for ConnectSandboxV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a ConnectSandboxV2 value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for ConnectSandboxV2 {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timeout: Vec<u32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing ConnectSandboxV2".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing ConnectSandboxV2".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(ConnectSandboxV2 {
            timeout: intermediate_rep.timeout.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<ConnectSandboxV2> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<ConnectSandboxV2>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<ConnectSandboxV2>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for ConnectSandboxV2 - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<ConnectSandboxV2> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <ConnectSandboxV2 as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into ConnectSandboxV2 - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// CPU cores for the sandbox
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct CpuCount {}

impl CpuCount {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> CpuCount {
        CpuCount {}
    }
}

/// Converts the CpuCount value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for CpuCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a CpuCount value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for CpuCount {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {}

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing CpuCount".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing CpuCount".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(CpuCount {})
    }
}

// Methods for converting between header::IntoHeaderValue<CpuCount> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<CpuCount>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<CpuCount>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for CpuCount - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<CpuCount> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <CpuCount as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into CpuCount - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct DiskMetrics {
    /// Mount point of the disk
    #[serde(rename = "mountPoint")]
    #[validate(custom(function = "check_xss_string"))]
    pub mount_point: String,

    /// Device name
    #[serde(rename = "device")]
    #[validate(custom(function = "check_xss_string"))]
    pub device: String,

    /// Filesystem type (e.g., ext4, xfs)
    #[serde(rename = "filesystemType")]
    #[validate(custom(function = "check_xss_string"))]
    pub filesystem_type: String,

    /// Used space in bytes
    #[serde(rename = "usedBytes")]
    pub used_bytes: u64,

    /// Total space in bytes
    #[serde(rename = "totalBytes")]
    pub total_bytes: u64,
}

impl DiskMetrics {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        mount_point: String,
        device: String,
        filesystem_type: String,
        used_bytes: u64,
        total_bytes: u64,
    ) -> DiskMetrics {
        DiskMetrics {
            mount_point,
            device,
            filesystem_type,
            used_bytes,
            total_bytes,
        }
    }
}

/// Converts the DiskMetrics value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for DiskMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("mountPoint".to_string()),
            Some(self.mount_point.to_string()),
            Some("device".to_string()),
            Some(self.device.to_string()),
            Some("filesystemType".to_string()),
            Some(self.filesystem_type.to_string()),
            Some("usedBytes".to_string()),
            Some(self.used_bytes.to_string()),
            Some("totalBytes".to_string()),
            Some(self.total_bytes.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a DiskMetrics value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for DiskMetrics {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub mount_point: Vec<String>,
            pub device: Vec<String>,
            pub filesystem_type: Vec<String>,
            pub used_bytes: Vec<u64>,
            pub total_bytes: Vec<u64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing DiskMetrics".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "mountPoint" => intermediate_rep.mount_point.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "device" => intermediate_rep.device.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "filesystemType" => intermediate_rep.filesystem_type.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "usedBytes" => intermediate_rep.used_bytes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "totalBytes" => intermediate_rep.total_bytes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing DiskMetrics".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(DiskMetrics {
            mount_point: intermediate_rep
                .mount_point
                .into_iter()
                .next()
                .ok_or_else(|| "mountPoint missing in DiskMetrics".to_string())?,
            device: intermediate_rep
                .device
                .into_iter()
                .next()
                .ok_or_else(|| "device missing in DiskMetrics".to_string())?,
            filesystem_type: intermediate_rep
                .filesystem_type
                .into_iter()
                .next()
                .ok_or_else(|| "filesystemType missing in DiskMetrics".to_string())?,
            used_bytes: intermediate_rep
                .used_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "usedBytes missing in DiskMetrics".to_string())?,
            total_bytes: intermediate_rep
                .total_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "totalBytes missing in DiskMetrics".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<DiskMetrics> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<DiskMetrics>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<DiskMetrics>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for DiskMetrics - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<DiskMetrics> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <DiskMetrics as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into DiskMetrics - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Disk size for the sandbox in MiB
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct DiskSizeMb {}

impl DiskSizeMb {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> DiskSizeMb {
        DiskSizeMb {}
    }
}

/// Converts the DiskSizeMb value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for DiskSizeMb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a DiskSizeMb value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for DiskSizeMb {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {}

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing DiskSizeMb".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing DiskSizeMb".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(DiskSizeMb {})
    }
}

// Methods for converting between header::IntoHeaderValue<DiskSizeMb> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<DiskSizeMb>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<DiskSizeMb>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for DiskSizeMb - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<DiskSizeMb> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <DiskSizeMb as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into DiskSizeMb - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Drive {
    /// Managed drive UUID.
    #[serde(rename = "driveID")]
    #[validate(custom(function = "check_xss_string"))]
    pub drive_id: String,

    /// Drive size in MiB.
    #[serde(rename = "sizeMB")]
    #[validate(range(min = 1u64))]
    pub size_mb: u64,

    /// Always true for managed drives (LUKS2 at rest).
    #[serde(rename = "encrypted")]
    pub encrypted: bool,

    #[serde(rename = "filesystem")]
    #[validate(nested)]
    pub filesystem: models::DriveFilesystem,

    /// Whether the drive is deleted with its owning sandbox.
    #[serde(rename = "ephemeral")]
    pub ephemeral: bool,

    #[serde(rename = "state")]
    #[validate(nested)]
    pub state: models::DriveState,

    /// Time when the drive record was created.
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Drive {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        drive_id: String,
        size_mb: u64,
        encrypted: bool,
        filesystem: models::DriveFilesystem,
        ephemeral: bool,
        state: models::DriveState,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Drive {
        Drive {
            drive_id,
            size_mb,
            encrypted,
            filesystem,
            ephemeral,
            state,
            created_at,
        }
    }
}

/// Converts the Drive value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Drive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("driveID".to_string()),
            Some(self.drive_id.to_string()),
            Some("sizeMB".to_string()),
            Some(self.size_mb.to_string()),
            Some("encrypted".to_string()),
            Some(self.encrypted.to_string()),
            // Skipping filesystem in query parameter serialization
            Some("ephemeral".to_string()),
            Some(self.ephemeral.to_string()),
            // Skipping state in query parameter serialization

            // Skipping createdAt in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Drive value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Drive {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub drive_id: Vec<String>,
            pub size_mb: Vec<u64>,
            pub encrypted: Vec<bool>,
            pub filesystem: Vec<models::DriveFilesystem>,
            pub ephemeral: Vec<bool>,
            pub state: Vec<models::DriveState>,
            pub created_at: Vec<chrono::DateTime<chrono::Utc>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Drive".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "driveID" => intermediate_rep.drive_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sizeMB" => intermediate_rep.size_mb.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "encrypted" => intermediate_rep.encrypted.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "filesystem" => intermediate_rep.filesystem.push(
                        <models::DriveFilesystem as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "ephemeral" => intermediate_rep.ephemeral.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(
                        <models::DriveState as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createdAt" => intermediate_rep.created_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Drive".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Drive {
            drive_id: intermediate_rep
                .drive_id
                .into_iter()
                .next()
                .ok_or_else(|| "driveID missing in Drive".to_string())?,
            size_mb: intermediate_rep
                .size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "sizeMB missing in Drive".to_string())?,
            encrypted: intermediate_rep
                .encrypted
                .into_iter()
                .next()
                .ok_or_else(|| "encrypted missing in Drive".to_string())?,
            filesystem: intermediate_rep
                .filesystem
                .into_iter()
                .next()
                .ok_or_else(|| "filesystem missing in Drive".to_string())?,
            ephemeral: intermediate_rep
                .ephemeral
                .into_iter()
                .next()
                .ok_or_else(|| "ephemeral missing in Drive".to_string())?,
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in Drive".to_string())?,
            created_at: intermediate_rep
                .created_at
                .into_iter()
                .next()
                .ok_or_else(|| "createdAt missing in Drive".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Drive> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Drive>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Drive>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Drive - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Drive> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => match <Drive as std::str::FromStr>::from_str(value) {
                std::result::Result::Ok(value) => {
                    std::result::Result::Ok(header::IntoHeaderValue(value))
                }
                std::result::Result::Err(err) => std::result::Result::Err(format!(
                    r#"Unable to convert header value '{value}' into Drive - {err}"#
                )),
            },
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Filesystem prepared inside a new managed drive. `ext4` formats an ext4 filesystem when the drive is created; `none` leaves the raw block device unformatted.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum DriveFilesystem {
    #[serde(rename = "ext4")]
    Ext4,
    #[serde(rename = "none")]
    None,
}

impl validator::Validate for DriveFilesystem {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for DriveFilesystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            DriveFilesystem::Ext4 => write!(f, "ext4"),
            DriveFilesystem::None => write!(f, "none"),
        }
    }
}

impl std::str::FromStr for DriveFilesystem {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "ext4" => std::result::Result::Ok(DriveFilesystem::Ext4),
            "none" => std::result::Result::Ok(DriveFilesystem::None),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// Lifecycle state of a managed drive. `reserved` and `attached` mean the drive is owned by a sandbox and cannot be deleted; `failed` records a drive whose create or delete operation did not complete.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum DriveState {
    #[serde(rename = "creating")]
    Creating,
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "reserved")]
    Reserved,
    #[serde(rename = "attached")]
    Attached,
    #[serde(rename = "deleting")]
    Deleting,
    #[serde(rename = "failed")]
    Failed,
}

impl validator::Validate for DriveState {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for DriveState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            DriveState::Creating => write!(f, "creating"),
            DriveState::Ready => write!(f, "ready"),
            DriveState::Reserved => write!(f, "reserved"),
            DriveState::Attached => write!(f, "attached"),
            DriveState::Deleting => write!(f, "deleting"),
            DriveState::Failed => write!(f, "failed"),
        }
    }
}

impl std::str::FromStr for DriveState {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "creating" => std::result::Result::Ok(DriveState::Creating),
            "ready" => std::result::Result::Ok(DriveState::Ready),
            "reserved" => std::result::Result::Ok(DriveState::Reserved),
            "attached" => std::result::Result::Ok(DriveState::Attached),
            "deleting" => std::result::Result::Ok(DriveState::Deleting),
            "failed" => std::result::Result::Ok(DriveState::Failed),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// Version of the envd running in the sandbox
#[derive(Debug, Clone, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct EnvdVersion(pub String);

impl validator::Validate for EnvdVersion {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::convert::From<String> for EnvdVersion {
    fn from(x: String) -> Self {
        EnvdVersion(x)
    }
}

impl std::fmt::Display for EnvdVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for EnvdVersion {
    type Err = std::string::ParseError;
    fn from_str(x: &str) -> std::result::Result<Self, Self::Err> {
        std::result::Result::Ok(EnvdVersion(x.to_string()))
    }
}

impl std::convert::From<EnvdVersion> for String {
    fn from(x: EnvdVersion) -> Self {
        x.0
    }
}

impl std::ops::Deref for EnvdVersion {
    type Target = String;
    fn deref(&self) -> &String {
        &self.0
    }
}

impl std::ops::DerefMut for EnvdVersion {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Error {
    /// Error code
    #[serde(rename = "code")]
    pub code: i32,

    /// Error
    #[serde(rename = "message")]
    #[validate(custom(function = "check_xss_string"))]
    pub message: String,
}

impl Error {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(code: i32, message: String) -> Error {
        Error { code, message }
    }
}

/// Converts the Error value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("code".to_string()),
            Some(self.code.to_string()),
            Some("message".to_string()),
            Some(self.message.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Error value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Error {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub code: Vec<i32>,
            pub message: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Error".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "code" => intermediate_rep.code.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "message" => intermediate_rep.message.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Error".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Error {
            code: intermediate_rep
                .code
                .into_iter()
                .next()
                .ok_or_else(|| "code missing in Error".to_string())?,
            message: intermediate_rep
                .message
                .into_iter()
                .next()
                .ok_or_else(|| "message missing in Error".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Error> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Error>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Error>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Error - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Error> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => match <Error as std::str::FromStr>::from_str(value) {
                std::result::Result::Ok(value) => {
                    std::result::Result::Ok(header::IntoHeaderValue(value))
                }
                std::result::Result::Err(err) => std::result::Result::Err(format!(
                    r#"Unable to convert header value '{value}' into Error - {err}"#
                )),
            },
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(tag = "type")]
#[allow(non_camel_case_types, clippy::large_enum_variant)]
pub enum FromImageRegistry {
    #[serde(alias = "aws")]
    AwsRegistry(models::AwsRegistry),
    #[serde(alias = "gcp")]
    GcpRegistry(models::GcpRegistry),
    #[serde(alias = "registry")]
    GeneralRegistry(models::GeneralRegistry),
}

impl validator::Validate for FromImageRegistry {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        match self {
            Self::AwsRegistry(v) => v.validate(),
            Self::GcpRegistry(v) => v.validate(),
            Self::GeneralRegistry(v) => v.validate(),
        }
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a FromImageRegistry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for FromImageRegistry {
    type Err = serde_json::Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        serde_json::from_str(s)
    }
}

impl serde::Serialize for FromImageRegistry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::AwsRegistry(x) => x.serialize(serializer),
            Self::GcpRegistry(x) => x.serialize(serializer),
            Self::GeneralRegistry(x) => x.serialize(serializer),
        }
    }
}

impl From<models::AwsRegistry> for FromImageRegistry {
    fn from(value: models::AwsRegistry) -> Self {
        Self::AwsRegistry(value)
    }
}
impl From<models::GcpRegistry> for FromImageRegistry {
    fn from(value: models::GcpRegistry) -> Self {
        Self::GcpRegistry(value)
    }
}
impl From<models::GeneralRegistry> for FromImageRegistry {
    fn from(value: models::GeneralRegistry) -> Self {
        Self::GeneralRegistry(value)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct GcpRegistry {
    /// Type of registry authentication
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(default = "GcpRegistry::_name_for_r_type")]
    #[serde(serialize_with = "GcpRegistry::_serialize_r_type")]
    #[serde(rename = "type")]
    #[validate(custom(function = "check_xss_string"))]
    pub r_type: String,

    /// Service Account JSON for GCP authentication
    #[serde(rename = "serviceAccountJson")]
    #[validate(custom(function = "check_xss_string"))]
    pub service_account_json: String,
}

impl GcpRegistry {
    fn _name_for_r_type() -> String {
        String::from("gcp")
    }

    fn _serialize_r_type<S>(_: &String, s: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        s.serialize_str(&Self::_name_for_r_type())
    }
}

impl GcpRegistry {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(service_account_json: String) -> GcpRegistry {
        GcpRegistry {
            r_type: Self::_name_for_r_type(),
            service_account_json,
        }
    }
}

/// Converts the GcpRegistry value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for GcpRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("type".to_string()),
            Some(self.r_type.to_string()),
            Some("serviceAccountJson".to_string()),
            Some(self.service_account_json.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a GcpRegistry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for GcpRegistry {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub r_type: Vec<String>,
            pub service_account_json: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing GcpRegistry".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "type" => intermediate_rep.r_type.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "serviceAccountJson" => intermediate_rep.service_account_json.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing GcpRegistry".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(GcpRegistry {
            r_type: intermediate_rep
                .r_type
                .into_iter()
                .next()
                .ok_or_else(|| "type missing in GcpRegistry".to_string())?,
            service_account_json: intermediate_rep
                .service_account_json
                .into_iter()
                .next()
                .ok_or_else(|| "serviceAccountJson missing in GcpRegistry".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<GcpRegistry> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<GcpRegistry>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<GcpRegistry>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for GcpRegistry - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<GcpRegistry> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <GcpRegistry as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into GcpRegistry - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct GeneralRegistry {
    /// Type of registry authentication
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(default = "GeneralRegistry::_name_for_r_type")]
    #[serde(serialize_with = "GeneralRegistry::_serialize_r_type")]
    #[serde(rename = "type")]
    #[validate(custom(function = "check_xss_string"))]
    pub r_type: String,

    /// Username to use for the registry
    #[serde(rename = "username")]
    #[validate(custom(function = "check_xss_string"))]
    pub username: String,

    /// Password to use for the registry
    #[serde(rename = "password")]
    #[validate(custom(function = "check_xss_string"))]
    pub password: String,
}

impl GeneralRegistry {
    fn _name_for_r_type() -> String {
        String::from("registry")
    }

    fn _serialize_r_type<S>(_: &String, s: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        s.serialize_str(&Self::_name_for_r_type())
    }
}

impl GeneralRegistry {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(username: String, password: String) -> GeneralRegistry {
        GeneralRegistry {
            r_type: Self::_name_for_r_type(),
            username,
            password,
        }
    }
}

/// Converts the GeneralRegistry value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for GeneralRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("type".to_string()),
            Some(self.r_type.to_string()),
            Some("username".to_string()),
            Some(self.username.to_string()),
            Some("password".to_string()),
            Some(self.password.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a GeneralRegistry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for GeneralRegistry {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub r_type: Vec<String>,
            pub username: Vec<String>,
            pub password: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing GeneralRegistry".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "type" => intermediate_rep.r_type.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "username" => intermediate_rep.username.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "password" => intermediate_rep.password.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing GeneralRegistry".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(GeneralRegistry {
            r_type: intermediate_rep
                .r_type
                .into_iter()
                .next()
                .ok_or_else(|| "type missing in GeneralRegistry".to_string())?,
            username: intermediate_rep
                .username
                .into_iter()
                .next()
                .ok_or_else(|| "username missing in GeneralRegistry".to_string())?,
            password: intermediate_rep
                .password
                .into_iter()
                .next()
                .ok_or_else(|| "password missing in GeneralRegistry".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<GeneralRegistry> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<GeneralRegistry>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<GeneralRegistry>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for GeneralRegistry - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<GeneralRegistry> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <GeneralRegistry as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into GeneralRegistry - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct ListedSandbox {
    /// Identifier of the template from which is the sandbox created
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Alias of the template
    #[serde(rename = "alias")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,

    /// Identifier of the sandbox
    #[serde(rename = "sandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    pub sandbox_id: String,

    /// Identifier of the client
    #[serde(rename = "clientID")]
    #[validate(custom(function = "check_xss_string"))]
    pub client_id: String,

    /// Time when the sandbox was started
    #[serde(rename = "startedAt")]
    pub started_at: chrono::DateTime<chrono::Utc>,

    /// Time when the sandbox will expire
    #[serde(rename = "endAt")]
    pub end_at: chrono::DateTime<chrono::Utc>,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    pub cpu_count: u32,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    pub memory_mb: u32,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    pub disk_size_mb: u32,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,

    #[serde(rename = "state")]
    #[validate(nested)]
    pub state: models::SandboxState,

    /// Version of the envd running in the sandbox
    #[serde(rename = "envdVersion")]
    #[validate(custom(function = "check_xss_string"))]
    pub envd_version: String,

    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,
}

impl ListedSandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        sandbox_id: String,
        client_id: String,
        started_at: chrono::DateTime<chrono::Utc>,
        end_at: chrono::DateTime<chrono::Utc>,
        cpu_count: u32,
        memory_mb: u32,
        disk_size_mb: u32,
        state: models::SandboxState,
        envd_version: String,
    ) -> ListedSandbox {
        ListedSandbox {
            template_id,
            alias: None,
            sandbox_id,
            client_id,
            started_at,
            end_at,
            cpu_count,
            memory_mb,
            disk_size_mb,
            metadata: None,
            state,
            envd_version,
            volume_mounts: None,
        }
    }
}

/// Converts the ListedSandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for ListedSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            self.alias
                .as_ref()
                .map(|alias| ["alias".to_string(), alias.to_string()].join(",")),
            Some("sandboxID".to_string()),
            Some(self.sandbox_id.to_string()),
            Some("clientID".to_string()),
            Some(self.client_id.to_string()),
            // Skipping startedAt in query parameter serialization

            // Skipping endAt in query parameter serialization
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memoryMB".to_string()),
            Some(self.memory_mb.to_string()),
            Some("diskSizeMB".to_string()),
            Some(self.disk_size_mb.to_string()),
            // Skipping metadata in query parameter serialization

            // Skipping state in query parameter serialization
            Some("envdVersion".to_string()),
            Some(self.envd_version.to_string()),
            // Skipping volumeMounts in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a ListedSandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for ListedSandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub alias: Vec<String>,
            pub sandbox_id: Vec<String>,
            pub client_id: Vec<String>,
            pub started_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub end_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub state: Vec<models::SandboxState>,
            pub envd_version: Vec<String>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing ListedSandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxID" => intermediate_rep.sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "clientID" => intermediate_rep.client_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "startedAt" => intermediate_rep.started_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "endAt" => intermediate_rep.end_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in ListedSandbox"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(
                        <models::SandboxState as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdVersion" => intermediate_rep.envd_version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in ListedSandbox"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing ListedSandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(ListedSandbox {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in ListedSandbox".to_string())?,
            alias: intermediate_rep.alias.into_iter().next(),
            sandbox_id: intermediate_rep
                .sandbox_id
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxID missing in ListedSandbox".to_string())?,
            client_id: intermediate_rep
                .client_id
                .into_iter()
                .next()
                .ok_or_else(|| "clientID missing in ListedSandbox".to_string())?,
            started_at: intermediate_rep
                .started_at
                .into_iter()
                .next()
                .ok_or_else(|| "startedAt missing in ListedSandbox".to_string())?,
            end_at: intermediate_rep
                .end_at
                .into_iter()
                .next()
                .ok_or_else(|| "endAt missing in ListedSandbox".to_string())?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in ListedSandbox".to_string())?,
            memory_mb: intermediate_rep
                .memory_mb
                .into_iter()
                .next()
                .ok_or_else(|| "memoryMB missing in ListedSandbox".to_string())?,
            disk_size_mb: intermediate_rep
                .disk_size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "diskSizeMB missing in ListedSandbox".to_string())?,
            metadata: intermediate_rep.metadata.into_iter().next(),
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in ListedSandbox".to_string())?,
            envd_version: intermediate_rep
                .envd_version
                .into_iter()
                .next()
                .ok_or_else(|| "envdVersion missing in ListedSandbox".to_string())?,
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<ListedSandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<ListedSandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<ListedSandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for ListedSandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<ListedSandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <ListedSandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into ListedSandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// State of the sandbox
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum LogLevel {
    #[serde(rename = "debug")]
    Debug,
    #[serde(rename = "info")]
    Info,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "error")]
    Error,
}

impl validator::Validate for LogLevel {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            LogLevel::Debug => write!(f, "debug"),
            LogLevel::Info => write!(f, "info"),
            LogLevel::Warn => write!(f, "warn"),
            LogLevel::Error => write!(f, "error"),
        }
    }
}

impl std::str::FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "debug" => std::result::Result::Ok(LogLevel::Debug),
            "info" => std::result::Result::Ok(LogLevel::Info),
            "warn" => std::result::Result::Ok(LogLevel::Warn),
            "error" => std::result::Result::Ok(LogLevel::Error),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// Direction of the logs that should be returned
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum LogsDirection {
    #[serde(rename = "forward")]
    LogsDirectionForward,
    #[serde(rename = "backward")]
    LogsDirectionBackward,
}

impl validator::Validate for LogsDirection {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for LogsDirection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            LogsDirection::LogsDirectionForward => write!(f, "forward"),
            LogsDirection::LogsDirectionBackward => write!(f, "backward"),
        }
    }
}

impl std::str::FromStr for LogsDirection {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "forward" => std::result::Result::Ok(LogsDirection::LogsDirectionForward),
            "backward" => std::result::Result::Ok(LogsDirection::LogsDirectionBackward),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// Source of the logs that should be returned
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum LogsSource {
    #[serde(rename = "temporary")]
    LogsSourceTemporary,
    #[serde(rename = "persistent")]
    LogsSourcePersistent,
}

impl validator::Validate for LogsSource {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for LogsSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            LogsSource::LogsSourceTemporary => write!(f, "temporary"),
            LogsSource::LogsSourcePersistent => write!(f, "persistent"),
        }
    }
}

impl std::str::FromStr for LogsSource {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "temporary" => std::result::Result::Ok(LogsSource::LogsSourceTemporary),
            "persistent" => std::result::Result::Ok(LogsSource::LogsSourcePersistent),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct MachineInfo {
    /// CPU family of the node
    #[serde(rename = "cpuFamily")]
    #[validate(custom(function = "check_xss_string"))]
    pub cpu_family: String,

    /// CPU model of the node
    #[serde(rename = "cpuModel")]
    #[validate(custom(function = "check_xss_string"))]
    pub cpu_model: String,

    /// CPU model name of the node
    #[serde(rename = "cpuModelName")]
    #[validate(custom(function = "check_xss_string"))]
    pub cpu_model_name: String,

    /// CPU architecture of the node
    #[serde(rename = "cpuArchitecture")]
    #[validate(custom(function = "check_xss_string"))]
    pub cpu_architecture: String,
}

impl MachineInfo {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        cpu_family: String,
        cpu_model: String,
        cpu_model_name: String,
        cpu_architecture: String,
    ) -> MachineInfo {
        MachineInfo {
            cpu_family,
            cpu_model,
            cpu_model_name,
            cpu_architecture,
        }
    }
}

/// Converts the MachineInfo value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for MachineInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("cpuFamily".to_string()),
            Some(self.cpu_family.to_string()),
            Some("cpuModel".to_string()),
            Some(self.cpu_model.to_string()),
            Some("cpuModelName".to_string()),
            Some(self.cpu_model_name.to_string()),
            Some("cpuArchitecture".to_string()),
            Some(self.cpu_architecture.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a MachineInfo value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for MachineInfo {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub cpu_family: Vec<String>,
            pub cpu_model: Vec<String>,
            pub cpu_model_name: Vec<String>,
            pub cpu_architecture: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing MachineInfo".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "cpuFamily" => intermediate_rep.cpu_family.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuModel" => intermediate_rep.cpu_model.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuModelName" => intermediate_rep.cpu_model_name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuArchitecture" => intermediate_rep.cpu_architecture.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing MachineInfo".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(MachineInfo {
            cpu_family: intermediate_rep
                .cpu_family
                .into_iter()
                .next()
                .ok_or_else(|| "cpuFamily missing in MachineInfo".to_string())?,
            cpu_model: intermediate_rep
                .cpu_model
                .into_iter()
                .next()
                .ok_or_else(|| "cpuModel missing in MachineInfo".to_string())?,
            cpu_model_name: intermediate_rep
                .cpu_model_name
                .into_iter()
                .next()
                .ok_or_else(|| "cpuModelName missing in MachineInfo".to_string())?,
            cpu_architecture: intermediate_rep
                .cpu_architecture
                .into_iter()
                .next()
                .ok_or_else(|| "cpuArchitecture missing in MachineInfo".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<MachineInfo> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<MachineInfo>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<MachineInfo>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for MachineInfo - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<MachineInfo> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <MachineInfo as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into MachineInfo - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Memory for the sandbox in MiB
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct MemoryMb {}

impl MemoryMb {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> MemoryMb {
        MemoryMb {}
    }
}

/// Converts the MemoryMb value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for MemoryMb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a MemoryMb value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for MemoryMb {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {}

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing MemoryMb".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing MemoryMb".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(MemoryMb {})
    }
}

// Methods for converting between header::IntoHeaderValue<MemoryMb> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<MemoryMb>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<MemoryMb>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for MemoryMb - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<MemoryMb> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <MemoryMb as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into MemoryMb - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NewColdSandbox {
    /// External OCI image reference, published OverlayBD description digest (sha256:...), or image tag (aenv/name[:tag]) to use as the sandbox rootfs. Published images and tags are resolved from the configured shared repository. Cold starts may pull and convert OCI layers on a cache miss and can take tens of seconds.
    #[serde(rename = "image")]
    #[validate(custom(function = "check_xss_string"))]
    pub image: String,

    /// Optional caller-chosen stable identity for this create operation. Reuse the same value when retrying the same request to get the original sandbox back instead of creating another one. Reusing the value for a different request is rejected as a conflict. When omitted, creates are not deduplicated.
    #[serde(rename = "requestID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,

    /// Optional opaque identity of the snapshot repository this request assumes, for example `posix:/srv/snapshots` or `oss:bucket/prefix`. When provided, it must match this node's configured repository identity or the request is rejected with 400. Cold starts do not read the snapshot repository; the field is validated so a portable base reference fails consistently instead of being silently ignored.
    #[serde(rename = "repository")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,

    /// Time to live for the sandbox in seconds.
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// Automatically pauses the sandbox after the timeout
    #[serde(rename = "autoPause")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_pause: Option<bool>,

    #[serde(rename = "autoResume")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_resume: Option<models::SandboxAutoResumeConfig>,

    /// Secure all system communication with sandbox
    #[serde(rename = "secure")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,

    /// Allow sandbox to access the internet. When set to false, it behaves the same as specifying denyOut to 0.0.0.0/0 in the network config.
    #[serde(rename = "allowInternetAccess")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_internet_access: Option<bool>,

    #[serde(rename = "network")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<models::SandboxNetworkConfig>,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,

    #[serde(rename = "envVars")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_vars: Option<std::collections::HashMap<String, String>>,

    /// Opaque JSON object interpreted only by the custom extension. An absent value and an empty object are equivalent: both mean empty params.
    #[serde(rename = "customExtensionParams")]
    #[validate(custom(function = "check_xss_map"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_extension_params: Option<std::collections::HashMap<String, crate::types::Object>>,

    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,

    /// CPU cores for the cold-start sandbox.
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_count: Option<u32>,

    /// Memory for the cold-start sandbox in MiB.
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_size_mb: Option<u32>,

    /// Attached drives for the cold-start sandbox. OCI image drives (`source.image`) keep their existing snapshot-capture behavior. Managed drives (`source.driveID`) are host devices outside the snapshot: they are never captured or inherited, and they remain owned by this sandbox until it is deleted or times out.
    #[serde(rename = "attachedDrives")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_drives: Option<Vec<models::AttachedDrive>>,

    /// Additional kernel command-line arguments appended to the Firecracker boot args for this cold-start sandbox. Arguments are whitespace-separated and may contain only 0-9, a-z, A-Z, underscore, hyphen, dot, slash, plus, or equals sign, so base64 values are allowed. The server also applies the firecracker.allowed_extra_boot_args_prefixes allowlist; non-matching or invalid arguments are silently ignored.
    #[serde(rename = "extraBootArgs")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_boot_args: Option<String>,
}

impl NewColdSandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(image: String) -> NewColdSandbox {
        NewColdSandbox {
            image,
            request_id: None,
            repository: None,
            timeout: Some(15),
            auto_pause: Some(true),
            auto_resume: None,
            secure: None,
            allow_internet_access: None,
            network: None,
            metadata: None,
            env_vars: None,
            custom_extension_params: None,
            volume_mounts: None,
            cpu_count: None,
            memory_mb: None,
            disk_size_mb: None,
            attached_drives: None,
            extra_boot_args: None,
        }
    }
}

/// Converts the NewColdSandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NewColdSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("image".to_string()),
            Some(self.image.to_string()),
            self.request_id
                .as_ref()
                .map(|request_id| ["requestID".to_string(), request_id.to_string()].join(",")),
            self.repository
                .as_ref()
                .map(|repository| ["repository".to_string(), repository.to_string()].join(",")),
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            self.auto_pause
                .as_ref()
                .map(|auto_pause| ["autoPause".to_string(), auto_pause.to_string()].join(",")),
            // Skipping autoResume in query parameter serialization
            self.secure
                .as_ref()
                .map(|secure| ["secure".to_string(), secure.to_string()].join(",")),
            self.allow_internet_access
                .as_ref()
                .map(|allow_internet_access| {
                    [
                        "allowInternetAccess".to_string(),
                        allow_internet_access.to_string(),
                    ]
                    .join(",")
                }),
            // Skipping network in query parameter serialization

            // Skipping metadata in query parameter serialization

            // Skipping envVars in query parameter serialization

            // Skipping customExtensionParams in query parameter serialization
            // Skipping customExtensionParams in query parameter serialization

            // Skipping volumeMounts in query parameter serialization
            self.cpu_count
                .as_ref()
                .map(|cpu_count| ["cpuCount".to_string(), cpu_count.to_string()].join(",")),
            self.memory_mb
                .as_ref()
                .map(|memory_mb| ["memoryMB".to_string(), memory_mb.to_string()].join(",")),
            self.disk_size_mb
                .as_ref()
                .map(|disk_size_mb| ["diskSizeMB".to_string(), disk_size_mb.to_string()].join(",")),
            // Skipping attachedDrives in query parameter serialization
            self.extra_boot_args.as_ref().map(|extra_boot_args| {
                ["extraBootArgs".to_string(), extra_boot_args.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NewColdSandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NewColdSandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub image: Vec<String>,
            pub request_id: Vec<String>,
            pub repository: Vec<String>,
            pub timeout: Vec<u32>,
            pub auto_pause: Vec<bool>,
            pub auto_resume: Vec<models::SandboxAutoResumeConfig>,
            pub secure: Vec<bool>,
            pub allow_internet_access: Vec<bool>,
            pub network: Vec<models::SandboxNetworkConfig>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub env_vars: Vec<std::collections::HashMap<String, String>>,
            pub custom_extension_params:
                Vec<std::collections::HashMap<String, crate::types::Object>>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub attached_drives: Vec<Vec<models::AttachedDrive>>,
            pub extra_boot_args: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NewColdSandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "image" => intermediate_rep.image.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "requestID" => intermediate_rep.request_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "repository" => intermediate_rep.repository.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoPause" => intermediate_rep.auto_pause.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoResume" => intermediate_rep.auto_resume.push(
                        <models::SandboxAutoResumeConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "secure" => intermediate_rep.secure.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "allowInternetAccess" => intermediate_rep.allow_internet_access.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "network" => intermediate_rep.network.push(
                        <models::SandboxNetworkConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewColdSandbox"
                                .to_string(),
                        );
                    }
                    "envVars" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewColdSandbox"
                                .to_string(),
                        );
                    }
                    "customExtensionParams" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewColdSandbox"
                                .to_string(),
                        );
                    }
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewColdSandbox"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "attachedDrives" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewColdSandbox"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "extraBootArgs" => intermediate_rep.extra_boot_args.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NewColdSandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NewColdSandbox {
            image: intermediate_rep
                .image
                .into_iter()
                .next()
                .ok_or_else(|| "image missing in NewColdSandbox".to_string())?,
            request_id: intermediate_rep.request_id.into_iter().next(),
            repository: intermediate_rep.repository.into_iter().next(),
            timeout: intermediate_rep.timeout.into_iter().next(),
            auto_pause: intermediate_rep.auto_pause.into_iter().next(),
            auto_resume: intermediate_rep.auto_resume.into_iter().next(),
            secure: intermediate_rep.secure.into_iter().next(),
            allow_internet_access: intermediate_rep.allow_internet_access.into_iter().next(),
            network: intermediate_rep.network.into_iter().next(),
            metadata: intermediate_rep.metadata.into_iter().next(),
            env_vars: intermediate_rep.env_vars.into_iter().next(),
            custom_extension_params: intermediate_rep.custom_extension_params.into_iter().next(),
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
            cpu_count: intermediate_rep.cpu_count.into_iter().next(),
            memory_mb: intermediate_rep.memory_mb.into_iter().next(),
            disk_size_mb: intermediate_rep.disk_size_mb.into_iter().next(),
            attached_drives: intermediate_rep.attached_drives.into_iter().next(),
            extra_boot_args: intermediate_rep.extra_boot_args.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NewColdSandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NewColdSandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NewColdSandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NewColdSandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NewColdSandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NewColdSandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NewColdSandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NewDrive {
    /// Drive size in MiB, fixed at creation. Must be at least 32 MiB to hold the LUKS2 header.
    #[serde(rename = "sizeMB")]
    #[validate(range(min = 32u64))]
    pub size_mb: u64,

    /// Must be true. Managed drives always use LUKS2 with a per-drive key wrapped by the node master key, because the LUKS header UUID is the verifiable on-device identity used to reject stale or foreign volumes. Setting false returns 400; there is no operator override.
    #[serde(rename = "encrypted")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<bool>,

    /// Filesystem to format at creation. Defaults to `ext4`.
    #[serde(rename = "filesystem")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<models::DriveFilesystem>,

    /// Delete the drive automatically when the owning sandbox is deleted, times out, or fails to start. Defaults to false (persistent).
    #[serde(rename = "ephemeral")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
}

impl NewDrive {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(size_mb: u64) -> NewDrive {
        NewDrive {
            size_mb,
            encrypted: Some(true),
            filesystem: None,
            ephemeral: Some(false),
        }
    }
}

/// Converts the NewDrive value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NewDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("sizeMB".to_string()),
            Some(self.size_mb.to_string()),
            self.encrypted
                .as_ref()
                .map(|encrypted| ["encrypted".to_string(), encrypted.to_string()].join(",")),
            // Skipping filesystem in query parameter serialization
            self.ephemeral
                .as_ref()
                .map(|ephemeral| ["ephemeral".to_string(), ephemeral.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NewDrive value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NewDrive {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub size_mb: Vec<u64>,
            pub encrypted: Vec<bool>,
            pub filesystem: Vec<models::DriveFilesystem>,
            pub ephemeral: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NewDrive".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "sizeMB" => intermediate_rep.size_mb.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "encrypted" => intermediate_rep.encrypted.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "filesystem" => intermediate_rep.filesystem.push(
                        <models::DriveFilesystem as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "ephemeral" => intermediate_rep.ephemeral.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NewDrive".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NewDrive {
            size_mb: intermediate_rep
                .size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "sizeMB missing in NewDrive".to_string())?,
            encrypted: intermediate_rep.encrypted.into_iter().next(),
            filesystem: intermediate_rep.filesystem.into_iter().next(),
            ephemeral: intermediate_rep.ephemeral.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NewDrive> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NewDrive>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NewDrive>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NewDrive - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NewDrive> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NewDrive as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NewDrive - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NewSandbox {
    /// Identifier of the required template/snapshot. Use POST /sandboxes-cold to create a sandbox directly from an external OCI image.
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Optional caller-chosen stable identity for this create operation. Reuse the same value when retrying the same request to get the original sandbox back instead of creating another one. Reusing the value for a different request is rejected as a conflict. When omitted, creates are not deduplicated.
    #[serde(rename = "requestID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,

    /// Optional opaque identity of the snapshot repository that holds the referenced template/snapshot, for example `posix:/srv/snapshots` or `oss:bucket/prefix`. When provided, it must match this node's configured repository identity or the request is rejected with 400, instead of silently resolving the reference from a different store. Omit it to use this node's configured repository.
    #[serde(rename = "repository")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,

    /// Time to live for the sandbox in seconds.
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// Automatically pauses the sandbox after the timeout
    #[serde(rename = "autoPause")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_pause: Option<bool>,

    #[serde(rename = "autoResume")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_resume: Option<models::SandboxAutoResumeConfig>,

    /// Secure all system communication with sandbox
    #[serde(rename = "secure")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,

    /// Allow sandbox to access the internet. When set to false, it behaves the same as specifying denyOut to 0.0.0.0/0 in the network config.
    #[serde(rename = "allow_internet_access")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_internet_access: Option<bool>,

    #[serde(rename = "network")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<models::SandboxNetworkConfig>,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,

    #[serde(rename = "envVars")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_vars: Option<std::collections::HashMap<String, String>>,

    /// Opaque JSON object interpreted only by the custom extension. An absent value and an empty object are equivalent: both mean empty params.
    #[serde(rename = "customExtensionParams")]
    #[validate(custom(function = "check_xss_map"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_extension_params: Option<std::collections::HashMap<String, crate::types::Object>>,

    /// MCP configuration for the sandbox
    #[serde(rename = "mcp")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Nullable<std::collections::HashMap<String, crate::types::Object>>>,

    /// Volumes to mount. If the snapshot already has volume mounts, providing this field, including an empty array, returns HTTP 400. Omit this field to restore the snapshot's volumes.
    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,

    /// Additional attached drives for this snapshot-launched sandbox. These are merged with any drives captured in the snapshot. Managed drives referenced by `source.driveID` are attached for this fork only and are never inherited from the snapshot.
    #[serde(rename = "attachedDrives")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_drives: Option<Vec<models::AttachedDrive>>,
}

impl NewSandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(template_id: String) -> NewSandbox {
        NewSandbox {
            template_id,
            request_id: None,
            repository: None,
            timeout: Some(15),
            auto_pause: Some(true),
            auto_resume: None,
            secure: None,
            allow_internet_access: None,
            network: None,
            metadata: None,
            env_vars: None,
            custom_extension_params: None,
            mcp: None,
            volume_mounts: None,
            attached_drives: None,
        }
    }
}

/// Converts the NewSandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NewSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            self.request_id
                .as_ref()
                .map(|request_id| ["requestID".to_string(), request_id.to_string()].join(",")),
            self.repository
                .as_ref()
                .map(|repository| ["repository".to_string(), repository.to_string()].join(",")),
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            self.auto_pause
                .as_ref()
                .map(|auto_pause| ["autoPause".to_string(), auto_pause.to_string()].join(",")),
            // Skipping autoResume in query parameter serialization
            self.secure
                .as_ref()
                .map(|secure| ["secure".to_string(), secure.to_string()].join(",")),
            self.allow_internet_access
                .as_ref()
                .map(|allow_internet_access| {
                    [
                        "allow_internet_access".to_string(),
                        allow_internet_access.to_string(),
                    ]
                    .join(",")
                }),
            // Skipping network in query parameter serialization

            // Skipping metadata in query parameter serialization

            // Skipping envVars in query parameter serialization

            // Skipping customExtensionParams in query parameter serialization
            // Skipping customExtensionParams in query parameter serialization

            // Skipping mcp in query parameter serialization
            // Skipping mcp in query parameter serialization

            // Skipping volumeMounts in query parameter serialization

            // Skipping attachedDrives in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NewSandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NewSandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub request_id: Vec<String>,
            pub repository: Vec<String>,
            pub timeout: Vec<u32>,
            pub auto_pause: Vec<bool>,
            pub auto_resume: Vec<models::SandboxAutoResumeConfig>,
            pub secure: Vec<bool>,
            pub allow_internet_access: Vec<bool>,
            pub network: Vec<models::SandboxNetworkConfig>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub env_vars: Vec<std::collections::HashMap<String, String>>,
            pub custom_extension_params:
                Vec<std::collections::HashMap<String, crate::types::Object>>,
            pub mcp: Vec<std::collections::HashMap<String, crate::types::Object>>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
            pub attached_drives: Vec<Vec<models::AttachedDrive>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NewSandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "requestID" => intermediate_rep.request_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "repository" => intermediate_rep.repository.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoPause" => intermediate_rep.auto_pause.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoResume" => intermediate_rep.auto_resume.push(
                        <models::SandboxAutoResumeConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "secure" => intermediate_rep.secure.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "allow_internet_access" => intermediate_rep.allow_internet_access.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "network" => intermediate_rep.network.push(
                        <models::SandboxNetworkConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    "envVars" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    "customExtensionParams" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    "mcp" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    "attachedDrives" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandbox"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NewSandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NewSandbox {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in NewSandbox".to_string())?,
            request_id: intermediate_rep.request_id.into_iter().next(),
            repository: intermediate_rep.repository.into_iter().next(),
            timeout: intermediate_rep.timeout.into_iter().next(),
            auto_pause: intermediate_rep.auto_pause.into_iter().next(),
            auto_resume: intermediate_rep.auto_resume.into_iter().next(),
            secure: intermediate_rep.secure.into_iter().next(),
            allow_internet_access: intermediate_rep.allow_internet_access.into_iter().next(),
            network: intermediate_rep.network.into_iter().next(),
            metadata: intermediate_rep.metadata.into_iter().next(),
            env_vars: intermediate_rep.env_vars.into_iter().next(),
            custom_extension_params: intermediate_rep.custom_extension_params.into_iter().next(),
            mcp: std::result::Result::Err(
                "Nullable types not supported in NewSandbox".to_string(),
            )?,
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
            attached_drives: intermediate_rep.attached_drives.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NewSandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NewSandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NewSandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NewSandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NewSandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NewSandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NewSandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Sandbox creation request. All system communication with the sandbox is always secured; the template's envd version must support secured access.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NewSandboxV2 {
    /// Identifier of the required template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Optional caller-chosen stable identity for this create operation. Reuse the same value when retrying the same request to get the original sandbox back instead of creating another one. Reusing the value for a different request is rejected as a conflict. When omitted, creates are not deduplicated.
    #[serde(rename = "requestID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,

    /// Optional opaque identity of the snapshot repository that holds the referenced template/snapshot, for example `posix:/srv/snapshots` or `oss:bucket/prefix`. When provided, it must match this node's configured repository identity or the request is rejected with 400, instead of silently resolving the reference from a different store. Omit it to use this node's configured repository.
    #[serde(rename = "repository")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,

    /// Time to live for the sandbox in seconds.
    #[serde(rename = "timeout")]
    #[validate(range(min = 1u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// Automatically pauses the sandbox after the timeout
    #[serde(rename = "autoPause")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_pause: Option<bool>,

    #[serde(rename = "autoResume")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_resume: Option<models::SandboxAutoResumeConfig>,

    /// Allow sandbox to access the internet. When set to false, it behaves the same as specifying denyOut to 0.0.0.0/0 in the network config.
    #[serde(rename = "allow_internet_access")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_internet_access: Option<bool>,

    #[serde(rename = "network")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<models::SandboxNetworkConfig>,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,

    #[serde(rename = "envVars")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_vars: Option<std::collections::HashMap<String, String>>,

    /// Opaque JSON object interpreted only by the custom extension. An absent value and an empty object are equivalent: both mean empty params.
    #[serde(rename = "customExtensionParams")]
    #[validate(custom(function = "check_xss_map"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_extension_params: Option<std::collections::HashMap<String, crate::types::Object>>,

    /// MCP configuration for the sandbox
    #[serde(rename = "mcp")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Nullable<std::collections::HashMap<String, crate::types::Object>>>,

    /// Volumes to mount. If the snapshot already has volume mounts, providing this field, including an empty array, returns HTTP 400. Omit this field to restore the snapshot's volumes.
    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,

    /// Image drives can only be added to snapshots without captured volumes or attached drives; otherwise providing this field, including an empty array, returns HTTP 400. Omit the field to restore captured drives. Managed-only attachments (`source.driveID`) may be added alongside captured drives and volumes in free reserved slots and are never inherited from the snapshot. A sandbox with managed attachments cannot be snapshotted or forked.
    #[serde(rename = "attachedDrives")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_drives: Option<Vec<models::AttachedDrive>>,
}

impl NewSandboxV2 {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(template_id: String) -> NewSandboxV2 {
        NewSandboxV2 {
            template_id,
            request_id: None,
            repository: None,
            timeout: Some(300),
            auto_pause: Some(true),
            auto_resume: None,
            allow_internet_access: None,
            network: None,
            metadata: None,
            env_vars: None,
            custom_extension_params: None,
            mcp: None,
            volume_mounts: None,
            attached_drives: None,
        }
    }
}

/// Converts the NewSandboxV2 value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NewSandboxV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            self.request_id
                .as_ref()
                .map(|request_id| ["requestID".to_string(), request_id.to_string()].join(",")),
            self.repository
                .as_ref()
                .map(|repository| ["repository".to_string(), repository.to_string()].join(",")),
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            self.auto_pause
                .as_ref()
                .map(|auto_pause| ["autoPause".to_string(), auto_pause.to_string()].join(",")),
            // Skipping autoResume in query parameter serialization
            self.allow_internet_access
                .as_ref()
                .map(|allow_internet_access| {
                    [
                        "allow_internet_access".to_string(),
                        allow_internet_access.to_string(),
                    ]
                    .join(",")
                }),
            // Skipping network in query parameter serialization

            // Skipping metadata in query parameter serialization

            // Skipping envVars in query parameter serialization

            // Skipping customExtensionParams in query parameter serialization
            // Skipping customExtensionParams in query parameter serialization

            // Skipping mcp in query parameter serialization
            // Skipping mcp in query parameter serialization

            // Skipping volumeMounts in query parameter serialization

            // Skipping attachedDrives in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NewSandboxV2 value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NewSandboxV2 {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub request_id: Vec<String>,
            pub repository: Vec<String>,
            pub timeout: Vec<u32>,
            pub auto_pause: Vec<bool>,
            pub auto_resume: Vec<models::SandboxAutoResumeConfig>,
            pub allow_internet_access: Vec<bool>,
            pub network: Vec<models::SandboxNetworkConfig>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub env_vars: Vec<std::collections::HashMap<String, String>>,
            pub custom_extension_params:
                Vec<std::collections::HashMap<String, crate::types::Object>>,
            pub mcp: Vec<std::collections::HashMap<String, crate::types::Object>>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
            pub attached_drives: Vec<Vec<models::AttachedDrive>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NewSandboxV2".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "requestID" => intermediate_rep.request_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "repository" => intermediate_rep.repository.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoPause" => intermediate_rep.auto_pause.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "autoResume" => intermediate_rep.auto_resume.push(
                        <models::SandboxAutoResumeConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "allow_internet_access" => intermediate_rep.allow_internet_access.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "network" => intermediate_rep.network.push(
                        <models::SandboxNetworkConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    "envVars" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    "customExtensionParams" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    "mcp" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    "attachedDrives" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NewSandboxV2"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NewSandboxV2".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NewSandboxV2 {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in NewSandboxV2".to_string())?,
            request_id: intermediate_rep.request_id.into_iter().next(),
            repository: intermediate_rep.repository.into_iter().next(),
            timeout: intermediate_rep.timeout.into_iter().next(),
            auto_pause: intermediate_rep.auto_pause.into_iter().next(),
            auto_resume: intermediate_rep.auto_resume.into_iter().next(),
            allow_internet_access: intermediate_rep.allow_internet_access.into_iter().next(),
            network: intermediate_rep.network.into_iter().next(),
            metadata: intermediate_rep.metadata.into_iter().next(),
            env_vars: intermediate_rep.env_vars.into_iter().next(),
            custom_extension_params: intermediate_rep.custom_extension_params.into_iter().next(),
            mcp: std::result::Result::Err(
                "Nullable types not supported in NewSandboxV2".to_string(),
            )?,
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
            attached_drives: intermediate_rep.attached_drives.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NewSandboxV2> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NewSandboxV2>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NewSandboxV2>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NewSandboxV2 - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NewSandboxV2> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NewSandboxV2 as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NewSandboxV2 - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NewVolume {
    /// Name of the volume
    #[serde(rename = "name")]
    #[validate(
            regex(path = *RE_NEWVOLUME_NAME),
          custom(function = "check_xss_string"),
    )]
    pub name: String,

    /// Volume size in MiB. Defaults to 65536 MiB (64 GiB) for empty volumes and forks. A volume created from an image takes the image's virtual size: omit this to use it, or pass it and it must match, otherwise the request fails with 400.
    #[serde(rename = "sizeMB")]
    #[validate(range(min = 1u64))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_mb: Option<u64>,

    /// Access mode (`ro` or `exclusive`).
    #[serde(rename = "mode")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    /// Existing volume ID or name to use as a COW source. An exclusive source must not be mounted by a sandbox; sandbox fork snapshots and publishes its owned volumes internally before creating child volumes.
    #[serde(rename = "fromVolume")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_volume: Option<String>,

    /// OCI or OverlayBD image reference for the initial content.
    #[serde(rename = "image")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,

    /// Allow repository garbage collection to delete this volume once no external volume alias targets it, it is not reserved, and the GC grace period has passed. Volumes created without this flag keep the historical never-collected behaviour.
    #[serde(rename = "gcWhenUnaliased")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gc_when_unaliased: Option<bool>,
}

lazy_static::lazy_static! {
    static ref RE_NEWVOLUME_NAME: regex::Regex = regex::Regex::new("^[a-zA-Z0-9_-]+$").unwrap();
}

impl NewVolume {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(name: String) -> NewVolume {
        NewVolume {
            name,
            size_mb: Some(65536),
            mode: None,
            from_volume: None,
            image: None,
            gc_when_unaliased: Some(false),
        }
    }
}

/// Converts the NewVolume value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NewVolume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("name".to_string()),
            Some(self.name.to_string()),
            self.size_mb
                .as_ref()
                .map(|size_mb| ["sizeMB".to_string(), size_mb.to_string()].join(",")),
            self.mode
                .as_ref()
                .map(|mode| ["mode".to_string(), mode.to_string()].join(",")),
            self.from_volume
                .as_ref()
                .map(|from_volume| ["fromVolume".to_string(), from_volume.to_string()].join(",")),
            self.image
                .as_ref()
                .map(|image| ["image".to_string(), image.to_string()].join(",")),
            self.gc_when_unaliased.as_ref().map(|gc_when_unaliased| {
                ["gcWhenUnaliased".to_string(), gc_when_unaliased.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NewVolume value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NewVolume {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub name: Vec<String>,
            pub size_mb: Vec<u64>,
            pub mode: Vec<String>,
            pub from_volume: Vec<String>,
            pub image: Vec<String>,
            pub gc_when_unaliased: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NewVolume".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "name" => intermediate_rep.name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sizeMB" => intermediate_rep.size_mb.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "mode" => intermediate_rep.mode.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "fromVolume" => intermediate_rep.from_volume.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "image" => intermediate_rep.image.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "gcWhenUnaliased" => intermediate_rep.gc_when_unaliased.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NewVolume".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NewVolume {
            name: intermediate_rep
                .name
                .into_iter()
                .next()
                .ok_or_else(|| "name missing in NewVolume".to_string())?,
            size_mb: intermediate_rep.size_mb.into_iter().next(),
            mode: intermediate_rep.mode.into_iter().next(),
            from_volume: intermediate_rep.from_volume.into_iter().next(),
            image: intermediate_rep.image.into_iter().next(),
            gc_when_unaliased: intermediate_rep.gc_when_unaliased.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NewVolume> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NewVolume>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NewVolume>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NewVolume - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NewVolume> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NewVolume as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NewVolume - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Node {
    /// Version of the orchestrator
    #[serde(rename = "version")]
    #[validate(custom(function = "check_xss_string"))]
    pub version: String,

    /// Commit of the orchestrator
    #[serde(rename = "commit")]
    #[validate(custom(function = "check_xss_string"))]
    pub commit: String,

    /// Identifier of the node
    #[serde(rename = "id")]
    #[validate(custom(function = "check_xss_string"))]
    pub id: String,

    /// Service instance identifier of the node
    #[serde(rename = "serviceInstanceID")]
    #[validate(custom(function = "check_xss_string"))]
    pub service_instance_id: String,

    /// Identifier of the cluster
    #[serde(rename = "clusterID")]
    #[validate(custom(function = "check_xss_string"))]
    pub cluster_id: String,

    #[serde(rename = "machineInfo")]
    #[validate(nested)]
    pub machine_info: models::MachineInfo,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::NodeStatus,

    /// Number of sandboxes running on the node
    #[serde(rename = "sandboxCount")]
    pub sandbox_count: u32,

    #[serde(rename = "metrics")]
    #[validate(nested)]
    pub metrics: models::NodeMetrics,

    /// Number of sandbox create successes
    #[serde(rename = "createSuccesses")]
    pub create_successes: u64,

    /// Number of sandbox create fails
    #[serde(rename = "createFails")]
    pub create_fails: u64,

    /// Number of starting Sandboxes
    #[serde(rename = "sandboxStartingCount")]
    pub sandbox_starting_count: u32,

    /// Number of sandboxes currently in the Paused state
    #[serde(rename = "sandboxPausedCount")]
    pub sandbox_paused_count: u32,
}

impl Node {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        version: String,
        commit: String,
        id: String,
        service_instance_id: String,
        cluster_id: String,
        machine_info: models::MachineInfo,
        status: models::NodeStatus,
        sandbox_count: u32,
        metrics: models::NodeMetrics,
        create_successes: u64,
        create_fails: u64,
        sandbox_starting_count: u32,
        sandbox_paused_count: u32,
    ) -> Node {
        Node {
            version,
            commit,
            id,
            service_instance_id,
            cluster_id,
            machine_info,
            status,
            sandbox_count,
            metrics,
            create_successes,
            create_fails,
            sandbox_starting_count,
            sandbox_paused_count,
        }
    }
}

/// Converts the Node value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("version".to_string()),
            Some(self.version.to_string()),
            Some("commit".to_string()),
            Some(self.commit.to_string()),
            Some("id".to_string()),
            Some(self.id.to_string()),
            Some("serviceInstanceID".to_string()),
            Some(self.service_instance_id.to_string()),
            Some("clusterID".to_string()),
            Some(self.cluster_id.to_string()),
            // Skipping machineInfo in query parameter serialization

            // Skipping status in query parameter serialization
            Some("sandboxCount".to_string()),
            Some(self.sandbox_count.to_string()),
            // Skipping metrics in query parameter serialization
            Some("createSuccesses".to_string()),
            Some(self.create_successes.to_string()),
            Some("createFails".to_string()),
            Some(self.create_fails.to_string()),
            Some("sandboxStartingCount".to_string()),
            Some(self.sandbox_starting_count.to_string()),
            Some("sandboxPausedCount".to_string()),
            Some(self.sandbox_paused_count.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Node value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Node {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub version: Vec<String>,
            pub commit: Vec<String>,
            pub id: Vec<String>,
            pub service_instance_id: Vec<String>,
            pub cluster_id: Vec<String>,
            pub machine_info: Vec<models::MachineInfo>,
            pub status: Vec<models::NodeStatus>,
            pub sandbox_count: Vec<u32>,
            pub metrics: Vec<models::NodeMetrics>,
            pub create_successes: Vec<u64>,
            pub create_fails: Vec<u64>,
            pub sandbox_starting_count: Vec<u32>,
            pub sandbox_paused_count: Vec<u32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Node".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "version" => intermediate_rep.version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "commit" => intermediate_rep.commit.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "id" => intermediate_rep.id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "serviceInstanceID" => intermediate_rep.service_instance_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "clusterID" => intermediate_rep.cluster_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "machineInfo" => intermediate_rep.machine_info.push(
                        <models::MachineInfo as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::NodeStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxCount" => intermediate_rep.sandbox_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "metrics" => intermediate_rep.metrics.push(
                        <models::NodeMetrics as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createSuccesses" => intermediate_rep.create_successes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createFails" => intermediate_rep.create_fails.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxStartingCount" => intermediate_rep.sandbox_starting_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxPausedCount" => intermediate_rep.sandbox_paused_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Node".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Node {
            version: intermediate_rep
                .version
                .into_iter()
                .next()
                .ok_or_else(|| "version missing in Node".to_string())?,
            commit: intermediate_rep
                .commit
                .into_iter()
                .next()
                .ok_or_else(|| "commit missing in Node".to_string())?,
            id: intermediate_rep
                .id
                .into_iter()
                .next()
                .ok_or_else(|| "id missing in Node".to_string())?,
            service_instance_id: intermediate_rep
                .service_instance_id
                .into_iter()
                .next()
                .ok_or_else(|| "serviceInstanceID missing in Node".to_string())?,
            cluster_id: intermediate_rep
                .cluster_id
                .into_iter()
                .next()
                .ok_or_else(|| "clusterID missing in Node".to_string())?,
            machine_info: intermediate_rep
                .machine_info
                .into_iter()
                .next()
                .ok_or_else(|| "machineInfo missing in Node".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in Node".to_string())?,
            sandbox_count: intermediate_rep
                .sandbox_count
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxCount missing in Node".to_string())?,
            metrics: intermediate_rep
                .metrics
                .into_iter()
                .next()
                .ok_or_else(|| "metrics missing in Node".to_string())?,
            create_successes: intermediate_rep
                .create_successes
                .into_iter()
                .next()
                .ok_or_else(|| "createSuccesses missing in Node".to_string())?,
            create_fails: intermediate_rep
                .create_fails
                .into_iter()
                .next()
                .ok_or_else(|| "createFails missing in Node".to_string())?,
            sandbox_starting_count: intermediate_rep
                .sandbox_starting_count
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxStartingCount missing in Node".to_string())?,
            sandbox_paused_count: intermediate_rep
                .sandbox_paused_count
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxPausedCount missing in Node".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Node> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Node>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Node>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Node - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Node> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => match <Node as std::str::FromStr>::from_str(value) {
                std::result::Result::Ok(value) => {
                    std::result::Result::Ok(header::IntoHeaderValue(value))
                }
                std::result::Result::Err(err) => std::result::Result::Err(format!(
                    r#"Unable to convert header value '{value}' into Node - {err}"#
                )),
            },
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NodeDetail {
    /// Identifier of the cluster
    #[serde(rename = "clusterID")]
    #[validate(custom(function = "check_xss_string"))]
    pub cluster_id: String,

    /// Version of the orchestrator
    #[serde(rename = "version")]
    #[validate(custom(function = "check_xss_string"))]
    pub version: String,

    /// Commit of the orchestrator
    #[serde(rename = "commit")]
    #[validate(custom(function = "check_xss_string"))]
    pub commit: String,

    /// Identifier of the node
    #[serde(rename = "id")]
    #[validate(custom(function = "check_xss_string"))]
    pub id: String,

    /// Service instance identifier of the node
    #[serde(rename = "serviceInstanceID")]
    #[validate(custom(function = "check_xss_string"))]
    pub service_instance_id: String,

    #[serde(rename = "machineInfo")]
    #[validate(nested)]
    pub machine_info: models::MachineInfo,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::NodeStatus,

    /// Number of sandboxes running on the node
    #[serde(rename = "sandboxCount")]
    pub sandbox_count: u32,

    #[serde(rename = "metrics")]
    #[validate(nested)]
    pub metrics: models::NodeMetrics,

    /// Number of sandbox create successes
    #[serde(rename = "createSuccesses")]
    pub create_successes: u64,

    /// Number of sandbox create fails
    #[serde(rename = "createFails")]
    pub create_fails: u64,

    /// Number of sandboxes currently in the Paused state
    #[serde(rename = "sandboxPausedCount")]
    pub sandbox_paused_count: u32,
}

impl NodeDetail {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        cluster_id: String,
        version: String,
        commit: String,
        id: String,
        service_instance_id: String,
        machine_info: models::MachineInfo,
        status: models::NodeStatus,
        sandbox_count: u32,
        metrics: models::NodeMetrics,
        create_successes: u64,
        create_fails: u64,
        sandbox_paused_count: u32,
    ) -> NodeDetail {
        NodeDetail {
            cluster_id,
            version,
            commit,
            id,
            service_instance_id,
            machine_info,
            status,
            sandbox_count,
            metrics,
            create_successes,
            create_fails,
            sandbox_paused_count,
        }
    }
}

/// Converts the NodeDetail value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NodeDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("clusterID".to_string()),
            Some(self.cluster_id.to_string()),
            Some("version".to_string()),
            Some(self.version.to_string()),
            Some("commit".to_string()),
            Some(self.commit.to_string()),
            Some("id".to_string()),
            Some(self.id.to_string()),
            Some("serviceInstanceID".to_string()),
            Some(self.service_instance_id.to_string()),
            // Skipping machineInfo in query parameter serialization

            // Skipping status in query parameter serialization
            Some("sandboxCount".to_string()),
            Some(self.sandbox_count.to_string()),
            // Skipping metrics in query parameter serialization
            Some("createSuccesses".to_string()),
            Some(self.create_successes.to_string()),
            Some("createFails".to_string()),
            Some(self.create_fails.to_string()),
            Some("sandboxPausedCount".to_string()),
            Some(self.sandbox_paused_count.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NodeDetail value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NodeDetail {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub cluster_id: Vec<String>,
            pub version: Vec<String>,
            pub commit: Vec<String>,
            pub id: Vec<String>,
            pub service_instance_id: Vec<String>,
            pub machine_info: Vec<models::MachineInfo>,
            pub status: Vec<models::NodeStatus>,
            pub sandbox_count: Vec<u32>,
            pub metrics: Vec<models::NodeMetrics>,
            pub create_successes: Vec<u64>,
            pub create_fails: Vec<u64>,
            pub sandbox_paused_count: Vec<u32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NodeDetail".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "clusterID" => intermediate_rep.cluster_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "version" => intermediate_rep.version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "commit" => intermediate_rep.commit.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "id" => intermediate_rep.id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "serviceInstanceID" => intermediate_rep.service_instance_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "machineInfo" => intermediate_rep.machine_info.push(
                        <models::MachineInfo as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::NodeStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxCount" => intermediate_rep.sandbox_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "metrics" => intermediate_rep.metrics.push(
                        <models::NodeMetrics as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createSuccesses" => intermediate_rep.create_successes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createFails" => intermediate_rep.create_fails.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxPausedCount" => intermediate_rep.sandbox_paused_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NodeDetail".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NodeDetail {
            cluster_id: intermediate_rep
                .cluster_id
                .into_iter()
                .next()
                .ok_or_else(|| "clusterID missing in NodeDetail".to_string())?,
            version: intermediate_rep
                .version
                .into_iter()
                .next()
                .ok_or_else(|| "version missing in NodeDetail".to_string())?,
            commit: intermediate_rep
                .commit
                .into_iter()
                .next()
                .ok_or_else(|| "commit missing in NodeDetail".to_string())?,
            id: intermediate_rep
                .id
                .into_iter()
                .next()
                .ok_or_else(|| "id missing in NodeDetail".to_string())?,
            service_instance_id: intermediate_rep
                .service_instance_id
                .into_iter()
                .next()
                .ok_or_else(|| "serviceInstanceID missing in NodeDetail".to_string())?,
            machine_info: intermediate_rep
                .machine_info
                .into_iter()
                .next()
                .ok_or_else(|| "machineInfo missing in NodeDetail".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in NodeDetail".to_string())?,
            sandbox_count: intermediate_rep
                .sandbox_count
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxCount missing in NodeDetail".to_string())?,
            metrics: intermediate_rep
                .metrics
                .into_iter()
                .next()
                .ok_or_else(|| "metrics missing in NodeDetail".to_string())?,
            create_successes: intermediate_rep
                .create_successes
                .into_iter()
                .next()
                .ok_or_else(|| "createSuccesses missing in NodeDetail".to_string())?,
            create_fails: intermediate_rep
                .create_fails
                .into_iter()
                .next()
                .ok_or_else(|| "createFails missing in NodeDetail".to_string())?,
            sandbox_paused_count: intermediate_rep
                .sandbox_paused_count
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxPausedCount missing in NodeDetail".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NodeDetail> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NodeDetail>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NodeDetail>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NodeDetail - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NodeDetail> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NodeDetail as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NodeDetail - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Node metrics
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct NodeMetrics {
    /// Number of allocated CPU cores for the active running sandboxes (excludes paused)
    #[serde(rename = "allocatedCPU")]
    pub allocated_cpu: u32,

    /// Node CPU usage percentage
    #[serde(rename = "cpuPercent")]
    pub cpu_percent: u32,

    /// Total number of CPU cores on the node
    #[serde(rename = "cpuCount")]
    pub cpu_count: u32,

    /// Amount of allocated memory in bytes for the active running sandboxes (excludes paused)
    #[serde(rename = "allocatedMemoryBytes")]
    pub allocated_memory_bytes: u64,

    /// Node memory used in bytes
    #[serde(rename = "memoryUsedBytes")]
    pub memory_used_bytes: u64,

    /// Total node memory in bytes
    #[serde(rename = "memoryTotalBytes")]
    pub memory_total_bytes: u64,

    /// Detailed metrics for each disk/mount point
    #[serde(rename = "disks")]
    #[validate(nested)]
    pub disks: Vec<models::DiskMetrics>,

    /// Sum of CPU reservations across all sandboxes currently in the Paused state
    #[serde(rename = "pausedAllocatedCPU")]
    pub paused_allocated_cpu: u32,

    /// Sum of memory reservations (bytes) across all sandboxes currently in the Paused state
    #[serde(rename = "pausedAllocatedMemoryBytes")]
    pub paused_allocated_memory_bytes: u64,
}

impl NodeMetrics {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        allocated_cpu: u32,
        cpu_percent: u32,
        cpu_count: u32,
        allocated_memory_bytes: u64,
        memory_used_bytes: u64,
        memory_total_bytes: u64,
        disks: Vec<models::DiskMetrics>,
        paused_allocated_cpu: u32,
        paused_allocated_memory_bytes: u64,
    ) -> NodeMetrics {
        NodeMetrics {
            allocated_cpu,
            cpu_percent,
            cpu_count,
            allocated_memory_bytes,
            memory_used_bytes,
            memory_total_bytes,
            disks,
            paused_allocated_cpu,
            paused_allocated_memory_bytes,
        }
    }
}

/// Converts the NodeMetrics value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for NodeMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("allocatedCPU".to_string()),
            Some(self.allocated_cpu.to_string()),
            Some("cpuPercent".to_string()),
            Some(self.cpu_percent.to_string()),
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("allocatedMemoryBytes".to_string()),
            Some(self.allocated_memory_bytes.to_string()),
            Some("memoryUsedBytes".to_string()),
            Some(self.memory_used_bytes.to_string()),
            Some("memoryTotalBytes".to_string()),
            Some(self.memory_total_bytes.to_string()),
            // Skipping disks in query parameter serialization
            Some("pausedAllocatedCPU".to_string()),
            Some(self.paused_allocated_cpu.to_string()),
            Some("pausedAllocatedMemoryBytes".to_string()),
            Some(self.paused_allocated_memory_bytes.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a NodeMetrics value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for NodeMetrics {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub allocated_cpu: Vec<u32>,
            pub cpu_percent: Vec<u32>,
            pub cpu_count: Vec<u32>,
            pub allocated_memory_bytes: Vec<u64>,
            pub memory_used_bytes: Vec<u64>,
            pub memory_total_bytes: Vec<u64>,
            pub disks: Vec<Vec<models::DiskMetrics>>,
            pub paused_allocated_cpu: Vec<u32>,
            pub paused_allocated_memory_bytes: Vec<u64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing NodeMetrics".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "allocatedCPU" => intermediate_rep.allocated_cpu.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuPercent" => intermediate_rep.cpu_percent.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "allocatedMemoryBytes" => intermediate_rep.allocated_memory_bytes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryUsedBytes" => intermediate_rep.memory_used_bytes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryTotalBytes" => intermediate_rep.memory_total_bytes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "disks" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in NodeMetrics"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "pausedAllocatedCPU" => intermediate_rep.paused_allocated_cpu.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "pausedAllocatedMemoryBytes" => {
                        intermediate_rep.paused_allocated_memory_bytes.push(
                            <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                        )
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing NodeMetrics".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(NodeMetrics {
            allocated_cpu: intermediate_rep
                .allocated_cpu
                .into_iter()
                .next()
                .ok_or_else(|| "allocatedCPU missing in NodeMetrics".to_string())?,
            cpu_percent: intermediate_rep
                .cpu_percent
                .into_iter()
                .next()
                .ok_or_else(|| "cpuPercent missing in NodeMetrics".to_string())?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in NodeMetrics".to_string())?,
            allocated_memory_bytes: intermediate_rep
                .allocated_memory_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "allocatedMemoryBytes missing in NodeMetrics".to_string())?,
            memory_used_bytes: intermediate_rep
                .memory_used_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "memoryUsedBytes missing in NodeMetrics".to_string())?,
            memory_total_bytes: intermediate_rep
                .memory_total_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "memoryTotalBytes missing in NodeMetrics".to_string())?,
            disks: intermediate_rep
                .disks
                .into_iter()
                .next()
                .ok_or_else(|| "disks missing in NodeMetrics".to_string())?,
            paused_allocated_cpu: intermediate_rep
                .paused_allocated_cpu
                .into_iter()
                .next()
                .ok_or_else(|| "pausedAllocatedCPU missing in NodeMetrics".to_string())?,
            paused_allocated_memory_bytes: intermediate_rep
                .paused_allocated_memory_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "pausedAllocatedMemoryBytes missing in NodeMetrics".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<NodeMetrics> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<NodeMetrics>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<NodeMetrics>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for NodeMetrics - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<NodeMetrics> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <NodeMetrics as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into NodeMetrics - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Status of the node. - draining: the node is bound to be shut down. It will not accept new sandboxes and will stop once all existing sandboxes are done.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum NodeStatus {
    #[serde(rename = "ready")]
    NodeStatusReady,
    #[serde(rename = "draining")]
    NodeStatusDraining,
    #[serde(rename = "connecting")]
    NodeStatusConnecting,
    #[serde(rename = "unhealthy")]
    NodeStatusUnhealthy,
}

impl validator::Validate for NodeStatus {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for NodeStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            NodeStatus::NodeStatusReady => write!(f, "ready"),
            NodeStatus::NodeStatusDraining => write!(f, "draining"),
            NodeStatus::NodeStatusConnecting => write!(f, "connecting"),
            NodeStatus::NodeStatusUnhealthy => write!(f, "unhealthy"),
        }
    }
}

impl std::str::FromStr for NodeStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "ready" => std::result::Result::Ok(NodeStatus::NodeStatusReady),
            "draining" => std::result::Result::Ok(NodeStatus::NodeStatusDraining),
            "connecting" => std::result::Result::Ok(NodeStatus::NodeStatusConnecting),
            "unhealthy" => std::result::Result::Ok(NodeStatus::NodeStatusUnhealthy),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// Sort direction
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum OrderDirection {
    #[serde(rename = "asc")]
    Asc,
    #[serde(rename = "desc")]
    Desc,
}

impl validator::Validate for OrderDirection {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for OrderDirection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            OrderDirection::Asc => write!(f, "asc"),
            OrderDirection::Desc => write!(f, "desc"),
        }
    }
}

impl std::str::FromStr for OrderDirection {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "asc" => std::result::Result::Ok(OrderDirection::Asc),
            "desc" => std::result::Result::Ok(OrderDirection::Desc),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct ResumedSandbox {
    /// Time to live for the sandbox in seconds.
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// Volumes to attach to the sandbox before it resumes. A paused sandbox that was paused without volumes can attach volumes at resume time; a paused sandbox that already has volumes must repeat its exact existing mount set. Omitting this field resumes the sandbox with the volumes it was paused with.
    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,

    /// Attribution labels for the claim this resume starts. Only keys in the reserved `preloop.attr.` namespace are accepted; any other key is rejected with 400. The stored keys under that prefix are replaced wholesale by this map, so labels of a previous claim never carry into the new one, while stored keys outside the prefix keep their values. The labels are written in the resume's own record update, before the sandbox starts, so the acquire path makes one durable write instead of a resume followed by a metadata update. Omit this field to resume with the sandbox's stored metadata unchanged. The resulting map obeys the `SandboxMetadata` limits, and the response carries the stored metadata.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

impl ResumedSandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> ResumedSandbox {
        ResumedSandbox {
            timeout: Some(15),
            volume_mounts: None,
            metadata: None,
        }
    }
}

/// Converts the ResumedSandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for ResumedSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            // Skipping volumeMounts in query parameter serialization

            // Skipping metadata in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a ResumedSandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for ResumedSandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timeout: Vec<u32>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing ResumedSandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in ResumedSandbox"
                                .to_string(),
                        );
                    }
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in ResumedSandbox"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing ResumedSandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(ResumedSandbox {
            timeout: intermediate_rep.timeout.into_iter().next(),
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
            metadata: intermediate_rep.metadata.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<ResumedSandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<ResumedSandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<ResumedSandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for ResumedSandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<ResumedSandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <ResumedSandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into ResumedSandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Sandbox {
    /// Identifier of the template from which is the sandbox created
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Identifier of the sandbox
    #[serde(rename = "sandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    pub sandbox_id: String,

    /// Alias of the template
    #[serde(rename = "alias")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,

    /// Identifier of the client
    #[serde(rename = "clientID")]
    #[validate(custom(function = "check_xss_string"))]
    pub client_id: String,

    /// Version of the envd running in the sandbox
    #[serde(rename = "envdVersion")]
    #[validate(custom(function = "check_xss_string"))]
    pub envd_version: String,

    /// Access token used for envd communication
    #[serde(rename = "envdAccessToken")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envd_access_token: Option<String>,

    /// Token required for accessing sandbox via proxy.
    #[serde(rename = "trafficAccessToken")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traffic_access_token: Option<Nullable<String>>,

    /// Base domain where the sandbox traffic is accessible
    #[serde(rename = "domain")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<Nullable<String>>,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

impl Sandbox {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        sandbox_id: String,
        client_id: String,
        envd_version: String,
    ) -> Sandbox {
        Sandbox {
            template_id,
            sandbox_id,
            alias: None,
            client_id,
            envd_version,
            envd_access_token: None,
            traffic_access_token: None,
            domain: None,
            metadata: None,
        }
    }
}

/// Converts the Sandbox value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Sandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("sandboxID".to_string()),
            Some(self.sandbox_id.to_string()),
            self.alias
                .as_ref()
                .map(|alias| ["alias".to_string(), alias.to_string()].join(",")),
            Some("clientID".to_string()),
            Some(self.client_id.to_string()),
            Some("envdVersion".to_string()),
            Some(self.envd_version.to_string()),
            self.envd_access_token.as_ref().map(|envd_access_token| {
                ["envdAccessToken".to_string(), envd_access_token.to_string()].join(",")
            }),
            self.traffic_access_token
                .as_ref()
                .map(|traffic_access_token| {
                    [
                        "trafficAccessToken".to_string(),
                        traffic_access_token
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.domain.as_ref().map(|domain| {
                [
                    "domain".to_string(),
                    domain
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            // Skipping metadata in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Sandbox value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Sandbox {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub sandbox_id: Vec<String>,
            pub alias: Vec<String>,
            pub client_id: Vec<String>,
            pub envd_version: Vec<String>,
            pub envd_access_token: Vec<String>,
            pub traffic_access_token: Vec<String>,
            pub domain: Vec<String>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Sandbox".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxID" => intermediate_rep.sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "clientID" => intermediate_rep.client_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdVersion" => intermediate_rep.envd_version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdAccessToken" => intermediate_rep.envd_access_token.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "trafficAccessToken" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Sandbox"
                                .to_string(),
                        );
                    }
                    "domain" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Sandbox"
                                .to_string(),
                        );
                    }
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in Sandbox"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Sandbox".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Sandbox {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in Sandbox".to_string())?,
            sandbox_id: intermediate_rep
                .sandbox_id
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxID missing in Sandbox".to_string())?,
            alias: intermediate_rep.alias.into_iter().next(),
            client_id: intermediate_rep
                .client_id
                .into_iter()
                .next()
                .ok_or_else(|| "clientID missing in Sandbox".to_string())?,
            envd_version: intermediate_rep
                .envd_version
                .into_iter()
                .next()
                .ok_or_else(|| "envdVersion missing in Sandbox".to_string())?,
            envd_access_token: intermediate_rep.envd_access_token.into_iter().next(),
            traffic_access_token: std::result::Result::Err(
                "Nullable types not supported in Sandbox".to_string(),
            )?,
            domain: std::result::Result::Err(
                "Nullable types not supported in Sandbox".to_string(),
            )?,
            metadata: intermediate_rep.metadata.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Sandbox> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Sandbox>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Sandbox>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Sandbox - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Sandbox> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <Sandbox as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into Sandbox - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Auto-resume configuration for paused sandboxes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxAutoResumeConfig {
    /// Auto-resume enabled flag for paused sandboxes. Default false.
    #[serde(rename = "enabled")]
    pub enabled: bool,
}

impl SandboxAutoResumeConfig {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxAutoResumeConfig {
        SandboxAutoResumeConfig { enabled: false }
    }
}

/// Converts the SandboxAutoResumeConfig value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxAutoResumeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> =
            vec![Some("enabled".to_string()), Some(self.enabled.to_string())];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxAutoResumeConfig value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxAutoResumeConfig {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub enabled: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxAutoResumeConfig".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "enabled" => intermediate_rep.enabled.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxAutoResumeConfig".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxAutoResumeConfig {
            enabled: intermediate_rep
                .enabled
                .into_iter()
                .next()
                .ok_or_else(|| "enabled missing in SandboxAutoResumeConfig".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxAutoResumeConfig> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxAutoResumeConfig>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxAutoResumeConfig>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxAutoResumeConfig - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxAutoResumeConfig> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxAutoResumeConfig as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxAutoResumeConfig - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Auto-resume enabled flag for paused sandboxes. Default false.
#[derive(Debug, Clone, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxAutoResumeEnabled(pub bool);

impl validator::Validate for SandboxAutoResumeEnabled {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::convert::From<bool> for SandboxAutoResumeEnabled {
    fn from(x: bool) -> Self {
        SandboxAutoResumeEnabled(x)
    }
}

impl std::convert::From<SandboxAutoResumeEnabled> for bool {
    fn from(x: SandboxAutoResumeEnabled) -> Self {
        x.0
    }
}

impl std::ops::Deref for SandboxAutoResumeEnabled {
    type Target = bool;
    fn deref(&self) -> &bool {
        &self.0
    }
}

impl std::ops::DerefMut for SandboxAutoResumeEnabled {
    fn deref_mut(&mut self) -> &mut bool {
        &mut self.0
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxDetail {
    /// Identifier of the template from which is the sandbox created
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Alias of the template
    #[serde(rename = "alias")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,

    /// Identifier of the sandbox
    #[serde(rename = "sandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    pub sandbox_id: String,

    /// Identifier of the client
    #[serde(rename = "clientID")]
    #[validate(custom(function = "check_xss_string"))]
    pub client_id: String,

    /// Time when the sandbox was started
    #[serde(rename = "startedAt")]
    pub started_at: chrono::DateTime<chrono::Utc>,

    /// Time when the sandbox will expire
    #[serde(rename = "endAt")]
    pub end_at: chrono::DateTime<chrono::Utc>,

    /// Version of the envd running in the sandbox
    #[serde(rename = "envdVersion")]
    #[validate(custom(function = "check_xss_string"))]
    pub envd_version: String,

    /// Access token used for envd communication
    #[serde(rename = "envdAccessToken")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envd_access_token: Option<String>,

    /// Whether internet access was explicitly enabled or disabled for the sandbox. Null means it was not explicitly set.
    #[serde(rename = "allowInternetAccess")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_internet_access: Option<Nullable<bool>>,

    /// Base domain where the sandbox traffic is accessible
    #[serde(rename = "domain")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<Nullable<String>>,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    pub cpu_count: u32,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    pub memory_mb: u32,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    pub disk_size_mb: u32,

    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,

    #[serde(rename = "state")]
    #[validate(nested)]
    pub state: models::SandboxState,

    #[serde(rename = "network")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<models::SandboxNetworkConfig>,

    #[serde(rename = "lifecycle")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<models::SandboxLifecycle>,

    #[serde(rename = "volumeMounts")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_mounts: Option<Vec<models::SandboxVolumeMount>>,

    #[serde(rename = "operation")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<models::SandboxOperation>,

    /// Resident set size (VmRSS) of the sandbox's Firecracker VMM process, in bytes, measured host-side from /proc. Present only while the sandbox is running and a live VMM process can be measured; absent for paused, stopped, or deleted sandboxes and for backends without a host process mapping.
    #[serde(rename = "vmmRssBytes")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vmm_rss_bytes: Option<i64>,

    /// Guest memory configured for the VM, in bytes. Reported alongside vmmRssBytes so a consumer can reason about the VMM's own resident footprint: vmmRssBytes includes the guest-occupied pages backing this region, so it is a lower bound on the VMM's non-guest overhead once the guest is fully resident. Present only when vmmRssBytes is present.
    #[serde(rename = "guestMemoryBytes")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_memory_bytes: Option<i64>,
}

impl SandboxDetail {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        sandbox_id: String,
        client_id: String,
        started_at: chrono::DateTime<chrono::Utc>,
        end_at: chrono::DateTime<chrono::Utc>,
        envd_version: String,
        cpu_count: u32,
        memory_mb: u32,
        disk_size_mb: u32,
        state: models::SandboxState,
    ) -> SandboxDetail {
        SandboxDetail {
            template_id,
            alias: None,
            sandbox_id,
            client_id,
            started_at,
            end_at,
            envd_version,
            envd_access_token: None,
            allow_internet_access: None,
            domain: None,
            cpu_count,
            memory_mb,
            disk_size_mb,
            metadata: None,
            state,
            network: None,
            lifecycle: None,
            volume_mounts: None,
            operation: None,
            vmm_rss_bytes: None,
            guest_memory_bytes: None,
        }
    }
}

/// Converts the SandboxDetail value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            self.alias
                .as_ref()
                .map(|alias| ["alias".to_string(), alias.to_string()].join(",")),
            Some("sandboxID".to_string()),
            Some(self.sandbox_id.to_string()),
            Some("clientID".to_string()),
            Some(self.client_id.to_string()),
            // Skipping startedAt in query parameter serialization

            // Skipping endAt in query parameter serialization
            Some("envdVersion".to_string()),
            Some(self.envd_version.to_string()),
            self.envd_access_token.as_ref().map(|envd_access_token| {
                ["envdAccessToken".to_string(), envd_access_token.to_string()].join(",")
            }),
            self.allow_internet_access
                .as_ref()
                .map(|allow_internet_access| {
                    [
                        "allowInternetAccess".to_string(),
                        allow_internet_access
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.domain.as_ref().map(|domain| {
                [
                    "domain".to_string(),
                    domain
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memoryMB".to_string()),
            Some(self.memory_mb.to_string()),
            Some("diskSizeMB".to_string()),
            Some(self.disk_size_mb.to_string()),
            // Skipping metadata in query parameter serialization

            // Skipping state in query parameter serialization

            // Skipping network in query parameter serialization

            // Skipping lifecycle in query parameter serialization

            // Skipping volumeMounts in query parameter serialization

            // Skipping operation in query parameter serialization
            self.vmm_rss_bytes.as_ref().map(|vmm_rss_bytes| {
                ["vmmRssBytes".to_string(), vmm_rss_bytes.to_string()].join(",")
            }),
            self.guest_memory_bytes.as_ref().map(|guest_memory_bytes| {
                [
                    "guestMemoryBytes".to_string(),
                    guest_memory_bytes.to_string(),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxDetail value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxDetail {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub alias: Vec<String>,
            pub sandbox_id: Vec<String>,
            pub client_id: Vec<String>,
            pub started_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub end_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub envd_version: Vec<String>,
            pub envd_access_token: Vec<String>,
            pub allow_internet_access: Vec<bool>,
            pub domain: Vec<String>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub state: Vec<models::SandboxState>,
            pub network: Vec<models::SandboxNetworkConfig>,
            pub lifecycle: Vec<models::SandboxLifecycle>,
            pub volume_mounts: Vec<Vec<models::SandboxVolumeMount>>,
            pub operation: Vec<models::SandboxOperation>,
            pub vmm_rss_bytes: Vec<i64>,
            pub guest_memory_bytes: Vec<i64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxDetail".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sandboxID" => intermediate_rep.sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "clientID" => intermediate_rep.client_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "startedAt" => intermediate_rep.started_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "endAt" => intermediate_rep.end_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdVersion" => intermediate_rep.envd_version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdAccessToken" => intermediate_rep.envd_access_token.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "allowInternetAccess" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SandboxDetail"
                            .to_string(),
                    ),
                    "domain" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SandboxDetail"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "metadata" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in SandboxDetail"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(
                        <models::SandboxState as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "network" => intermediate_rep.network.push(
                        <models::SandboxNetworkConfig as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "lifecycle" => intermediate_rep.lifecycle.push(
                        <models::SandboxLifecycle as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "volumeMounts" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in SandboxDetail"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "operation" => intermediate_rep.operation.push(
                        <models::SandboxOperation as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "vmmRssBytes" => intermediate_rep.vmm_rss_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestMemoryBytes" => intermediate_rep.guest_memory_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxDetail".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxDetail {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in SandboxDetail".to_string())?,
            alias: intermediate_rep.alias.into_iter().next(),
            sandbox_id: intermediate_rep
                .sandbox_id
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxID missing in SandboxDetail".to_string())?,
            client_id: intermediate_rep
                .client_id
                .into_iter()
                .next()
                .ok_or_else(|| "clientID missing in SandboxDetail".to_string())?,
            started_at: intermediate_rep
                .started_at
                .into_iter()
                .next()
                .ok_or_else(|| "startedAt missing in SandboxDetail".to_string())?,
            end_at: intermediate_rep
                .end_at
                .into_iter()
                .next()
                .ok_or_else(|| "endAt missing in SandboxDetail".to_string())?,
            envd_version: intermediate_rep
                .envd_version
                .into_iter()
                .next()
                .ok_or_else(|| "envdVersion missing in SandboxDetail".to_string())?,
            envd_access_token: intermediate_rep.envd_access_token.into_iter().next(),
            allow_internet_access: std::result::Result::Err(
                "Nullable types not supported in SandboxDetail".to_string(),
            )?,
            domain: std::result::Result::Err(
                "Nullable types not supported in SandboxDetail".to_string(),
            )?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in SandboxDetail".to_string())?,
            memory_mb: intermediate_rep
                .memory_mb
                .into_iter()
                .next()
                .ok_or_else(|| "memoryMB missing in SandboxDetail".to_string())?,
            disk_size_mb: intermediate_rep
                .disk_size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "diskSizeMB missing in SandboxDetail".to_string())?,
            metadata: intermediate_rep.metadata.into_iter().next(),
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in SandboxDetail".to_string())?,
            network: intermediate_rep.network.into_iter().next(),
            lifecycle: intermediate_rep.lifecycle.into_iter().next(),
            volume_mounts: intermediate_rep.volume_mounts.into_iter().next(),
            operation: intermediate_rep.operation.into_iter().next(),
            vmm_rss_bytes: intermediate_rep.vmm_rss_bytes.into_iter().next(),
            guest_memory_bytes: intermediate_rep.guest_memory_bytes.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxDetail> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxDetail>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxDetail>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxDetail - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxDetail> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxDetail as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxDetail - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxForkRequest {
    /// Time to live for the new forked sandboxes in seconds. When omitted, each fork inherits the source sandbox timeout.
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// Number of forked sandboxes to create. All forks boot from the same snapshot, so the snapshot is captured once regardless of count. Each fork succeeds or fails independently; the outcome of each is reported in its entry of the response list.
    #[serde(rename = "count")]
    #[validate(range(min = 1u32, max = 100u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,

    /// Managed drives to attach to the fork. Uses the same schema and validation as sandbox start. Drives are exclusive, so at most one fork may be requested (`count` must be 1) when this field is set; other counts return 400. The source sandbox must not already have managed drives attached when it is captured as the fork golden.
    #[serde(rename = "attachedDrives")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_drives: Option<Vec<models::AttachedDrive>>,
}

impl SandboxForkRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxForkRequest {
        SandboxForkRequest {
            timeout: None,
            count: Some(1),
            attached_drives: None,
        }
    }
}

/// Converts the SandboxForkRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxForkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            self.count
                .as_ref()
                .map(|count| ["count".to_string(), count.to_string()].join(",")),
            // Skipping attachedDrives in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxForkRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxForkRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timeout: Vec<u32>,
            pub count: Vec<u32>,
            pub attached_drives: Vec<Vec<models::AttachedDrive>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxForkRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "count" => intermediate_rep.count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "attachedDrives" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in SandboxForkRequest"
                            .to_string(),
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxForkRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxForkRequest {
            timeout: intermediate_rep.timeout.into_iter().next(),
            count: intermediate_rep.count.into_iter().next(),
            attached_drives: intermediate_rep.attached_drives.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxForkRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxForkRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxForkRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxForkRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxForkRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxForkRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxForkRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Result of one requested fork. Exactly one of sandbox or error is set: sandbox when the fork started successfully, error when it failed to start.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxForkResult {
    #[serde(rename = "sandbox")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<models::Sandbox>,

    #[serde(rename = "error")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<models::Error>,
}

impl SandboxForkResult {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxForkResult {
        SandboxForkResult {
            sandbox: None,
            error: None,
        }
    }
}

/// Converts the SandboxForkResult value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxForkResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping sandbox in query parameter serialization

            // Skipping error in query parameter serialization

        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxForkResult value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxForkResult {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub sandbox: Vec<models::Sandbox>,
            pub error: Vec<models::Error>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxForkResult".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "sandbox" => intermediate_rep.sandbox.push(
                        <models::Sandbox as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "error" => intermediate_rep.error.push(
                        <models::Error as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxForkResult".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxForkResult {
            sandbox: intermediate_rep.sandbox.into_iter().next(),
            error: intermediate_rep.error.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxForkResult> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxForkResult>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxForkResult>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxForkResult - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxForkResult> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxForkResult as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxForkResult - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Sandbox lifecycle policy returned by sandbox info.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxLifecycle {
    /// Whether the sandbox can auto-resume.
    #[serde(rename = "autoResume")]
    pub auto_resume: bool,

    #[serde(rename = "onTimeout")]
    #[validate(nested)]
    pub on_timeout: models::SandboxOnTimeout,
}

impl SandboxLifecycle {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(auto_resume: bool, on_timeout: models::SandboxOnTimeout) -> SandboxLifecycle {
        SandboxLifecycle {
            auto_resume,
            on_timeout,
        }
    }
}

/// Converts the SandboxLifecycle value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxLifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("autoResume".to_string()),
            Some(self.auto_resume.to_string()),
            // Skipping onTimeout in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxLifecycle value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxLifecycle {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub auto_resume: Vec<bool>,
            pub on_timeout: Vec<models::SandboxOnTimeout>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxLifecycle".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "autoResume" => intermediate_rep.auto_resume.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "onTimeout" => intermediate_rep.on_timeout.push(
                        <models::SandboxOnTimeout as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxLifecycle".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxLifecycle {
            auto_resume: intermediate_rep
                .auto_resume
                .into_iter()
                .next()
                .ok_or_else(|| "autoResume missing in SandboxLifecycle".to_string())?,
            on_timeout: intermediate_rep
                .on_timeout
                .into_iter()
                .next()
                .ok_or_else(|| "onTimeout missing in SandboxLifecycle".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxLifecycle> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxLifecycle>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxLifecycle>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxLifecycle - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxLifecycle> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxLifecycle as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxLifecycle - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxLogEntry {
    /// Timestamp of the log entry
    #[serde(rename = "timestamp")]
    pub timestamp: chrono::DateTime<chrono::Utc>,

    /// Log message content
    #[serde(rename = "message")]
    #[validate(custom(function = "check_xss_string"))]
    pub message: String,

    #[serde(rename = "level")]
    #[validate(nested)]
    pub level: models::LogLevel,

    #[serde(rename = "fields")]
    #[validate(custom(function = "check_xss_map_string"))]
    pub fields: std::collections::HashMap<String, String>,
}

impl SandboxLogEntry {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        timestamp: chrono::DateTime<chrono::Utc>,
        message: String,
        level: models::LogLevel,
        fields: std::collections::HashMap<String, String>,
    ) -> SandboxLogEntry {
        SandboxLogEntry {
            timestamp,
            message,
            level,
            fields,
        }
    }
}

/// Converts the SandboxLogEntry value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxLogEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping timestamp in query parameter serialization
            Some("message".to_string()),
            Some(self.message.to_string()),
            // Skipping level in query parameter serialization

            // Skipping fields in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxLogEntry value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxLogEntry {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timestamp: Vec<chrono::DateTime<chrono::Utc>>,
            pub message: Vec<String>,
            pub level: Vec<models::LogLevel>,
            pub fields: Vec<std::collections::HashMap<String, String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxLogEntry".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timestamp" => intermediate_rep.timestamp.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "message" => intermediate_rep.message.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "level" => intermediate_rep.level.push(
                        <models::LogLevel as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "fields" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in SandboxLogEntry"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxLogEntry".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxLogEntry {
            timestamp: intermediate_rep
                .timestamp
                .into_iter()
                .next()
                .ok_or_else(|| "timestamp missing in SandboxLogEntry".to_string())?,
            message: intermediate_rep
                .message
                .into_iter()
                .next()
                .ok_or_else(|| "message missing in SandboxLogEntry".to_string())?,
            level: intermediate_rep
                .level
                .into_iter()
                .next()
                .ok_or_else(|| "level missing in SandboxLogEntry".to_string())?,
            fields: intermediate_rep
                .fields
                .into_iter()
                .next()
                .ok_or_else(|| "fields missing in SandboxLogEntry".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxLogEntry> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxLogEntry>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxLogEntry>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxLogEntry - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxLogEntry> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxLogEntry as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxLogEntry - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxLogsV2Response {
    /// Sandbox logs structured
    #[serde(rename = "logs")]
    #[validate(nested)]
    pub logs: Vec<models::SandboxLogEntry>,
}

impl SandboxLogsV2Response {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(logs: Vec<models::SandboxLogEntry>) -> SandboxLogsV2Response {
        SandboxLogsV2Response { logs }
    }
}

/// Converts the SandboxLogsV2Response value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxLogsV2Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping logs in query parameter serialization

        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxLogsV2Response value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxLogsV2Response {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub logs: Vec<Vec<models::SandboxLogEntry>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxLogsV2Response".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "logs" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxLogsV2Response".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxLogsV2Response".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxLogsV2Response {
            logs: intermediate_rep
                .logs
                .into_iter()
                .next()
                .ok_or_else(|| "logs missing in SandboxLogsV2Response".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxLogsV2Response> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxLogsV2Response>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxLogsV2Response>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxLogsV2Response - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxLogsV2Response> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxLogsV2Response as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxLogsV2Response - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Metadata changes for a sandbox. The keys in `remove` are deleted first, then the keys in `metadata` are set or overwritten, so a key listed in both ends up set. Keys listed in neither keep their current values. Removing a key that is not set is a no-op. Each key in `metadata` must be at most 128 bytes and each value at most 1024 bytes. Each key in `remove` must be non-empty and at most 4096 bytes, and the `remove` list holds at most 64 keys. The merged map holds at most 64 entries, except that a request which only removes keys (an empty `metadata`) may leave the map above the limit as long as the result is smaller than the stored map: removals never add entries, so a map that predates the limits can still be shrunk batch by batch. Otherwise the request is rejected with 400.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxMetadataUpdate {
    /// Metadata of the sandbox. A sandbox's metadata map is limited to 64 entries, with keys of at most 128 bytes and values of at most 1024 bytes. The limits are enforced both when the sandbox is created and when PATCH /sandboxes/{sandboxID}/metadata merges keys; a request whose metadata exceeds them is rejected with 400. Keys with the `preloop.attr.` prefix are the reserved attribution namespace: they identify the claim, such as the run, job and attempt, that holds the sandbox. `POST /sandboxes/{sandboxID}/resume` replaces them wholesale instead of merging them, so labels of a previous claim never outlive it.
    #[serde(rename = "metadata")]
    #[validate(custom(function = "check_xss_map_string"))]
    pub metadata: std::collections::HashMap<String, String>,

    /// Keys to delete from the sandbox's metadata before metadata is applied.
    #[serde(rename = "remove")]
    #[validate(length(max = 64), custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove: Option<Vec<String>>,
}

impl SandboxMetadataUpdate {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(metadata: std::collections::HashMap<String, String>) -> SandboxMetadataUpdate {
        SandboxMetadataUpdate {
            metadata,
            remove: None,
        }
    }
}

/// Converts the SandboxMetadataUpdate value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxMetadataUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping metadata in query parameter serialization
            self.remove.as_ref().map(|remove| {
                [
                    "remove".to_string(),
                    remove
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxMetadataUpdate value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxMetadataUpdate {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub metadata: Vec<std::collections::HashMap<String, String>>,
            pub remove: Vec<Vec<String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxMetadataUpdate".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "metadata" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxMetadataUpdate".to_string()),
                    "remove" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxMetadataUpdate".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxMetadataUpdate".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxMetadataUpdate {
            metadata: intermediate_rep
                .metadata
                .into_iter()
                .next()
                .ok_or_else(|| "metadata missing in SandboxMetadataUpdate".to_string())?,
            remove: intermediate_rep.remove.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxMetadataUpdate> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxMetadataUpdate>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxMetadataUpdate>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxMetadataUpdate - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxMetadataUpdate> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxMetadataUpdate as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxMetadataUpdate - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// One resource sample of a running sandbox. Host fields are measured by the node from the VMM process and are always present; a sample is never dropped because a guest source is unavailable. Guest fields are optional estimates reported by the guest and must not be used for billing. Metrics are never a billing source.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxMetric {
    /// Timestamp of the metric entry
    #[serde(rename = "timestamp")]
    pub timestamp: chrono::DateTime<chrono::Utc>,

    /// Timestamp of the metric entry in Unix time (seconds since epoch)
    #[serde(rename = "timestampUnix")]
    pub timestamp_unix: i64,

    /// Number of vCPUs the sandbox was configured with
    #[serde(rename = "cpuCount")]
    pub cpu_count: i32,

    /// Guest memory the sandbox was configured with, in bytes
    #[serde(rename = "memTotal")]
    pub mem_total: i64,

    /// Cumulative host CPU time consumed by the VMM process, in microseconds. Host-measured.
    #[serde(rename = "hostCpuUsec")]
    pub host_cpu_usec: i64,

    /// Average host CPU percentage over the window since the previous sample, across the configured vCPUs. Omitted on the first sample of a meter generation. Host-measured.
    #[serde(rename = "hostCpuPct")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_cpu_pct: Option<f32>,

    /// Resident bytes of the VMM process (VmRSS + VmSwap). Host-measured.
    #[serde(rename = "hostMemResident")]
    pub host_mem_resident: i64,

    /// Bytes only this sandbox holds (anonymous, shared-memory, and swapped pages). Host-measured.
    #[serde(rename = "hostMemPrivate")]
    pub host_mem_private: i64,

    /// Largest host resident bytes observed since the previous metrics read. Host-measured, resets on read.
    #[serde(rename = "hostMemResidentPeak")]
    pub host_mem_resident_peak: i64,

    /// Guest used memory (total minus available) from balloon statistics. Guest-reported estimate; absent when balloon statistics are unavailable or stale.
    #[serde(rename = "guestMemUsed")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_mem_used: Option<i64>,

    /// Largest guest used memory observed since the previous metrics read. Guest-reported estimate; resets on read.
    #[serde(rename = "guestMemUsedPeak")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_mem_used_peak: Option<i64>,

    /// Guest page cache from balloon statistics (disk_caches). Guest-reported.
    #[serde(rename = "guestMemCache")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_mem_cache: Option<i64>,

    /// Cumulative guest OOM kills from balloon statistics. Guest-reported.
    #[serde(rename = "guestOomKills")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_oom_kills: Option<i64>,

    /// Cumulative guest allocation stalls from balloon statistics. Guest-reported.
    #[serde(rename = "guestAllocStalls")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_alloc_stalls: Option<i64>,

    /// Guest CPU usage percentage reported by envd. Guest-reported.
    #[serde(rename = "guestCpuPct")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_cpu_pct: Option<f32>,

    /// Guest filesystem used bytes reported by envd. Guest-reported.
    #[serde(rename = "guestDiskUsed")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_disk_used: Option<i64>,

    /// Guest filesystem total bytes reported by envd. Guest-reported.
    #[serde(rename = "guestDiskTotal")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_disk_total: Option<i64>,
}

impl SandboxMetric {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        timestamp: chrono::DateTime<chrono::Utc>,
        timestamp_unix: i64,
        cpu_count: i32,
        mem_total: i64,
        host_cpu_usec: i64,
        host_mem_resident: i64,
        host_mem_private: i64,
        host_mem_resident_peak: i64,
    ) -> SandboxMetric {
        SandboxMetric {
            timestamp,
            timestamp_unix,
            cpu_count,
            mem_total,
            host_cpu_usec,
            host_cpu_pct: None,
            host_mem_resident,
            host_mem_private,
            host_mem_resident_peak,
            guest_mem_used: None,
            guest_mem_used_peak: None,
            guest_mem_cache: None,
            guest_oom_kills: None,
            guest_alloc_stalls: None,
            guest_cpu_pct: None,
            guest_disk_used: None,
            guest_disk_total: None,
        }
    }
}

/// Converts the SandboxMetric value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping timestamp in query parameter serialization
            Some("timestampUnix".to_string()),
            Some(self.timestamp_unix.to_string()),
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memTotal".to_string()),
            Some(self.mem_total.to_string()),
            Some("hostCpuUsec".to_string()),
            Some(self.host_cpu_usec.to_string()),
            self.host_cpu_pct
                .as_ref()
                .map(|host_cpu_pct| ["hostCpuPct".to_string(), host_cpu_pct.to_string()].join(",")),
            Some("hostMemResident".to_string()),
            Some(self.host_mem_resident.to_string()),
            Some("hostMemPrivate".to_string()),
            Some(self.host_mem_private.to_string()),
            Some("hostMemResidentPeak".to_string()),
            Some(self.host_mem_resident_peak.to_string()),
            self.guest_mem_used.as_ref().map(|guest_mem_used| {
                ["guestMemUsed".to_string(), guest_mem_used.to_string()].join(",")
            }),
            self.guest_mem_used_peak
                .as_ref()
                .map(|guest_mem_used_peak| {
                    [
                        "guestMemUsedPeak".to_string(),
                        guest_mem_used_peak.to_string(),
                    ]
                    .join(",")
                }),
            self.guest_mem_cache.as_ref().map(|guest_mem_cache| {
                ["guestMemCache".to_string(), guest_mem_cache.to_string()].join(",")
            }),
            self.guest_oom_kills.as_ref().map(|guest_oom_kills| {
                ["guestOomKills".to_string(), guest_oom_kills.to_string()].join(",")
            }),
            self.guest_alloc_stalls.as_ref().map(|guest_alloc_stalls| {
                [
                    "guestAllocStalls".to_string(),
                    guest_alloc_stalls.to_string(),
                ]
                .join(",")
            }),
            self.guest_cpu_pct.as_ref().map(|guest_cpu_pct| {
                ["guestCpuPct".to_string(), guest_cpu_pct.to_string()].join(",")
            }),
            self.guest_disk_used.as_ref().map(|guest_disk_used| {
                ["guestDiskUsed".to_string(), guest_disk_used.to_string()].join(",")
            }),
            self.guest_disk_total.as_ref().map(|guest_disk_total| {
                ["guestDiskTotal".to_string(), guest_disk_total.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxMetric value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxMetric {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timestamp: Vec<chrono::DateTime<chrono::Utc>>,
            pub timestamp_unix: Vec<i64>,
            pub cpu_count: Vec<i32>,
            pub mem_total: Vec<i64>,
            pub host_cpu_usec: Vec<i64>,
            pub host_cpu_pct: Vec<f32>,
            pub host_mem_resident: Vec<i64>,
            pub host_mem_private: Vec<i64>,
            pub host_mem_resident_peak: Vec<i64>,
            pub guest_mem_used: Vec<i64>,
            pub guest_mem_used_peak: Vec<i64>,
            pub guest_mem_cache: Vec<i64>,
            pub guest_oom_kills: Vec<i64>,
            pub guest_alloc_stalls: Vec<i64>,
            pub guest_cpu_pct: Vec<f32>,
            pub guest_disk_used: Vec<i64>,
            pub guest_disk_total: Vec<i64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxMetric".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timestamp" => intermediate_rep.timestamp.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "timestampUnix" => intermediate_rep.timestamp_unix.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memTotal" => intermediate_rep.mem_total.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "hostCpuUsec" => intermediate_rep.host_cpu_usec.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "hostCpuPct" => intermediate_rep.host_cpu_pct.push(
                        <f32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "hostMemResident" => intermediate_rep.host_mem_resident.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "hostMemPrivate" => intermediate_rep.host_mem_private.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "hostMemResidentPeak" => intermediate_rep.host_mem_resident_peak.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestMemUsed" => intermediate_rep.guest_mem_used.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestMemUsedPeak" => intermediate_rep.guest_mem_used_peak.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestMemCache" => intermediate_rep.guest_mem_cache.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestOomKills" => intermediate_rep.guest_oom_kills.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestAllocStalls" => intermediate_rep.guest_alloc_stalls.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestCpuPct" => intermediate_rep.guest_cpu_pct.push(
                        <f32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestDiskUsed" => intermediate_rep.guest_disk_used.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestDiskTotal" => intermediate_rep.guest_disk_total.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxMetric".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxMetric {
            timestamp: intermediate_rep
                .timestamp
                .into_iter()
                .next()
                .ok_or_else(|| "timestamp missing in SandboxMetric".to_string())?,
            timestamp_unix: intermediate_rep
                .timestamp_unix
                .into_iter()
                .next()
                .ok_or_else(|| "timestampUnix missing in SandboxMetric".to_string())?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in SandboxMetric".to_string())?,
            mem_total: intermediate_rep
                .mem_total
                .into_iter()
                .next()
                .ok_or_else(|| "memTotal missing in SandboxMetric".to_string())?,
            host_cpu_usec: intermediate_rep
                .host_cpu_usec
                .into_iter()
                .next()
                .ok_or_else(|| "hostCpuUsec missing in SandboxMetric".to_string())?,
            host_cpu_pct: intermediate_rep.host_cpu_pct.into_iter().next(),
            host_mem_resident: intermediate_rep
                .host_mem_resident
                .into_iter()
                .next()
                .ok_or_else(|| "hostMemResident missing in SandboxMetric".to_string())?,
            host_mem_private: intermediate_rep
                .host_mem_private
                .into_iter()
                .next()
                .ok_or_else(|| "hostMemPrivate missing in SandboxMetric".to_string())?,
            host_mem_resident_peak: intermediate_rep
                .host_mem_resident_peak
                .into_iter()
                .next()
                .ok_or_else(|| "hostMemResidentPeak missing in SandboxMetric".to_string())?,
            guest_mem_used: intermediate_rep.guest_mem_used.into_iter().next(),
            guest_mem_used_peak: intermediate_rep.guest_mem_used_peak.into_iter().next(),
            guest_mem_cache: intermediate_rep.guest_mem_cache.into_iter().next(),
            guest_oom_kills: intermediate_rep.guest_oom_kills.into_iter().next(),
            guest_alloc_stalls: intermediate_rep.guest_alloc_stalls.into_iter().next(),
            guest_cpu_pct: intermediate_rep.guest_cpu_pct.into_iter().next(),
            guest_disk_used: intermediate_rep.guest_disk_used.into_iter().next(),
            guest_disk_total: intermediate_rep.guest_disk_total.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxMetric> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxMetric>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxMetric>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxMetric - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxMetric> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxMetric as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxMetric - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxNetworkConfig {
    /// Specify if the sandbox URLs should be accessible only with authentication.
    #[serde(rename = "allowPublicTraffic")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_public_traffic: Option<bool>,

    /// List of allowed destinations for egress traffic. Each entry can be a CIDR block (e.g. \"8.8.8.8/32\"), a bare IP address (e.g. \"8.8.8.8\"), or a domain name (e.g. \"example.com\", \"*.example.com\"). Allowed entries always take precedence over denied entries.
    #[serde(rename = "allowOut")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_out: Option<Vec<String>>,

    /// List of denied CIDR blocks or IP addresses for egress traffic. Domain names are not supported for deny rules.
    #[serde(rename = "denyOut")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_out: Option<Vec<String>>,

    /// Specify host mask which will be used for all sandbox requests
    #[serde(rename = "maskRequestHost")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask_request_host: Option<String>,
}

impl SandboxNetworkConfig {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxNetworkConfig {
        SandboxNetworkConfig {
            allow_public_traffic: Some(true),
            allow_out: None,
            deny_out: None,
            mask_request_host: None,
        }
    }
}

/// Converts the SandboxNetworkConfig value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxNetworkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.allow_public_traffic
                .as_ref()
                .map(|allow_public_traffic| {
                    [
                        "allowPublicTraffic".to_string(),
                        allow_public_traffic.to_string(),
                    ]
                    .join(",")
                }),
            self.allow_out.as_ref().map(|allow_out| {
                [
                    "allowOut".to_string(),
                    allow_out
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.deny_out.as_ref().map(|deny_out| {
                [
                    "denyOut".to_string(),
                    deny_out
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.mask_request_host.as_ref().map(|mask_request_host| {
                ["maskRequestHost".to_string(), mask_request_host.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxNetworkConfig value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxNetworkConfig {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub allow_public_traffic: Vec<bool>,
            pub allow_out: Vec<Vec<String>>,
            pub deny_out: Vec<Vec<String>>,
            pub mask_request_host: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxNetworkConfig".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "allowPublicTraffic" => intermediate_rep.allow_public_traffic.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "allowOut" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxNetworkConfig".to_string()),
                    "denyOut" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxNetworkConfig".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "maskRequestHost" => intermediate_rep.mask_request_host.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxNetworkConfig".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxNetworkConfig {
            allow_public_traffic: intermediate_rep.allow_public_traffic.into_iter().next(),
            allow_out: intermediate_rep.allow_out.into_iter().next(),
            deny_out: intermediate_rep.deny_out.into_iter().next(),
            mask_request_host: intermediate_rep.mask_request_host.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxNetworkConfig> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxNetworkConfig>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxNetworkConfig>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxNetworkConfig - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxNetworkConfig> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxNetworkConfig as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxNetworkConfig - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Network configuration update for a running sandbox. Replaces the current egress rules with the provided configuration. Omitting a field clears it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxNetworkUpdateConfig {
    /// List of allowed destinations for egress traffic. Each entry can be a CIDR block (e.g. \"8.8.8.8/32\"), a bare IP address (e.g. \"8.8.8.8\"), or a domain name (e.g. \"example.com\", \"*.example.com\"). Allowed entries always take precedence over denied entries.
    #[serde(rename = "allowOut")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_out: Option<Vec<String>>,

    /// List of denied CIDR blocks or IP addresses for egress traffic. Domain names are not supported for deny rules.
    #[serde(rename = "denyOut")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_out: Option<Vec<String>>,

    /// Allow sandbox to access the internet. When set to false, it behaves the same as specifying denyOut to 0.0.0.0/0 in the network config.
    #[serde(rename = "allow_internet_access")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_internet_access: Option<bool>,
}

impl SandboxNetworkUpdateConfig {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxNetworkUpdateConfig {
        SandboxNetworkUpdateConfig {
            allow_out: None,
            deny_out: None,
            allow_internet_access: None,
        }
    }
}

/// Converts the SandboxNetworkUpdateConfig value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxNetworkUpdateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.allow_out.as_ref().map(|allow_out| {
                [
                    "allowOut".to_string(),
                    allow_out
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.deny_out.as_ref().map(|deny_out| {
                [
                    "denyOut".to_string(),
                    deny_out
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.allow_internet_access
                .as_ref()
                .map(|allow_internet_access| {
                    [
                        "allow_internet_access".to_string(),
                        allow_internet_access.to_string(),
                    ]
                    .join(",")
                }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxNetworkUpdateConfig value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxNetworkUpdateConfig {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub allow_out: Vec<Vec<String>>,
            pub deny_out: Vec<Vec<String>>,
            pub allow_internet_access: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxNetworkUpdateConfig".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "allowOut" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxNetworkUpdateConfig".to_string()),
                    "denyOut" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxNetworkUpdateConfig".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "allow_internet_access" => intermediate_rep.allow_internet_access.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxNetworkUpdateConfig".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxNetworkUpdateConfig {
            allow_out: intermediate_rep.allow_out.into_iter().next(),
            deny_out: intermediate_rep.deny_out.into_iter().next(),
            allow_internet_access: intermediate_rep.allow_internet_access.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxNetworkUpdateConfig> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxNetworkUpdateConfig>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxNetworkUpdateConfig>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxNetworkUpdateConfig - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxNetworkUpdateConfig> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxNetworkUpdateConfig as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxNetworkUpdateConfig - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Action taken when the sandbox times out.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum SandboxOnTimeout {
    #[serde(rename = "kill")]
    Kill,
    #[serde(rename = "pause")]
    Pause,
}

impl validator::Validate for SandboxOnTimeout {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for SandboxOnTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            SandboxOnTimeout::Kill => write!(f, "kill"),
            SandboxOnTimeout::Pause => write!(f, "pause"),
        }
    }
}

impl std::str::FromStr for SandboxOnTimeout {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "kill" => std::result::Result::Ok(SandboxOnTimeout::Kill),
            "pause" => std::result::Result::Ok(SandboxOnTimeout::Pause),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// An asynchronous create or resume (`async=true`). Progress moves only when the work does: a new `stage` or more `bytesDone`. A record that stops changing means the work stopped.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxOperation {
    /// Identifier of the sandbox the operation creates or resumes
    #[serde(rename = "sandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    pub sandbox_id: String,

    #[serde(rename = "kind")]
    #[validate(nested)]
    pub kind: models::SandboxOperationKind,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::SandboxOperationStatus,

    #[serde(rename = "startedAt")]
    pub started_at: chrono::DateTime<chrono::Utc>,

    /// What the work is doing now. A create from an image reports `resolve_rootfs`, `fetch_manifest`, `fetch_image_config`, `download_layers`, `convert_layers`; a create from a snapshot reports `load_snapshot`; then, for either, `resolve_attached_drives`, `create_sandbox`, `attach_rootfs`, `prepare_drives`, `start_firecracker`, and a fresh boot `setup_network`, `configure_vm`, `boot`, while a snapshot restore reports `attach_memory`, `load_vm_state`, `resume_vcpus`; and last `wait_guest_agent`, `init_guest`, `reseal` (clones only) and `running`. A resume reports `resume`, then the restore stages. Stages a path does not have are skipped.
    #[serde(rename = "stage")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,

    /// When the current stage began
    #[serde(rename = "stageAt")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_at: Option<chrono::DateTime<chrono::Utc>>,

    /// Image layer bytes available locally so far, downloaded or already cached. Present once the layers are known; may fall back when a download is retried.
    #[serde(rename = "bytesDone")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<i64>,

    /// Size of the image's layers
    #[serde(rename = "bytesTotal")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<i64>,

    #[serde(rename = "finishedAt")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,

    /// Why the operation failed
    #[serde(rename = "error")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// HTTP status the synchronous request would have answered the failure with
    #[serde(rename = "errorCode")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i32>,
}

impl SandboxOperation {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        sandbox_id: String,
        kind: models::SandboxOperationKind,
        status: models::SandboxOperationStatus,
        started_at: chrono::DateTime<chrono::Utc>,
    ) -> SandboxOperation {
        SandboxOperation {
            sandbox_id,
            kind,
            status,
            started_at,
            stage: None,
            stage_at: None,
            bytes_done: None,
            bytes_total: None,
            finished_at: None,
            error: None,
            error_code: None,
        }
    }
}

/// Converts the SandboxOperation value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("sandboxID".to_string()),
            Some(self.sandbox_id.to_string()),
            // Skipping kind in query parameter serialization

            // Skipping status in query parameter serialization

            // Skipping startedAt in query parameter serialization
            self.stage
                .as_ref()
                .map(|stage| ["stage".to_string(), stage.to_string()].join(",")),
            // Skipping stageAt in query parameter serialization
            self.bytes_done
                .as_ref()
                .map(|bytes_done| ["bytesDone".to_string(), bytes_done.to_string()].join(",")),
            self.bytes_total
                .as_ref()
                .map(|bytes_total| ["bytesTotal".to_string(), bytes_total.to_string()].join(",")),
            // Skipping finishedAt in query parameter serialization
            self.error
                .as_ref()
                .map(|error| ["error".to_string(), error.to_string()].join(",")),
            self.error_code
                .as_ref()
                .map(|error_code| ["errorCode".to_string(), error_code.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxOperation value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxOperation {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub sandbox_id: Vec<String>,
            pub kind: Vec<models::SandboxOperationKind>,
            pub status: Vec<models::SandboxOperationStatus>,
            pub started_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub stage: Vec<String>,
            pub stage_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub bytes_done: Vec<i64>,
            pub bytes_total: Vec<i64>,
            pub finished_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub error: Vec<String>,
            pub error_code: Vec<i32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxOperation".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "sandboxID" => intermediate_rep.sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "kind" => intermediate_rep.kind.push(
                        <models::SandboxOperationKind as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::SandboxOperationStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "startedAt" => intermediate_rep.started_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "stage" => intermediate_rep.stage.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "stageAt" => intermediate_rep.stage_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesDone" => intermediate_rep.bytes_done.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesTotal" => intermediate_rep.bytes_total.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "finishedAt" => intermediate_rep.finished_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "error" => intermediate_rep.error.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "errorCode" => intermediate_rep.error_code.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxOperation".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxOperation {
            sandbox_id: intermediate_rep
                .sandbox_id
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxID missing in SandboxOperation".to_string())?,
            kind: intermediate_rep
                .kind
                .into_iter()
                .next()
                .ok_or_else(|| "kind missing in SandboxOperation".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in SandboxOperation".to_string())?,
            started_at: intermediate_rep
                .started_at
                .into_iter()
                .next()
                .ok_or_else(|| "startedAt missing in SandboxOperation".to_string())?,
            stage: intermediate_rep.stage.into_iter().next(),
            stage_at: intermediate_rep.stage_at.into_iter().next(),
            bytes_done: intermediate_rep.bytes_done.into_iter().next(),
            bytes_total: intermediate_rep.bytes_total.into_iter().next(),
            finished_at: intermediate_rep.finished_at.into_iter().next(),
            error: intermediate_rep.error.into_iter().next(),
            error_code: intermediate_rep.error_code.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxOperation> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxOperation>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxOperation>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxOperation - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxOperation> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxOperation as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxOperation - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum SandboxOperationKind {
    #[serde(rename = "create")]
    Create,
    #[serde(rename = "resume")]
    Resume,
}

impl validator::Validate for SandboxOperationKind {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for SandboxOperationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            SandboxOperationKind::Create => write!(f, "create"),
            SandboxOperationKind::Resume => write!(f, "resume"),
        }
    }
}

impl std::str::FromStr for SandboxOperationKind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "create" => std::result::Result::Ok(SandboxOperationKind::Create),
            "resume" => std::result::Result::Ok(SandboxOperationKind::Resume),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

/// `creating` and `resuming` while the work runs; `running` once the sandbox is up; `failed` with `error` otherwise.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum SandboxOperationStatus {
    #[serde(rename = "creating")]
    Creating,
    #[serde(rename = "resuming")]
    Resuming,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "failed")]
    Failed,
}

impl validator::Validate for SandboxOperationStatus {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for SandboxOperationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            SandboxOperationStatus::Creating => write!(f, "creating"),
            SandboxOperationStatus::Resuming => write!(f, "resuming"),
            SandboxOperationStatus::Running => write!(f, "running"),
            SandboxOperationStatus::Failed => write!(f, "failed"),
        }
    }
}

impl std::str::FromStr for SandboxOperationStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "creating" => std::result::Result::Ok(SandboxOperationStatus::Creating),
            "resuming" => std::result::Result::Ok(SandboxOperationStatus::Resuming),
            "running" => std::result::Result::Ok(SandboxOperationStatus::Running),
            "failed" => std::result::Result::Ok(SandboxOperationStatus::Failed),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxRefreshRequest {
    /// Duration for which the sandbox should be kept alive in seconds
    #[serde(rename = "duration")]
    #[validate(range(min = 0u16, max = 3600u16))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u16>,
}

impl SandboxRefreshRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxRefreshRequest {
        SandboxRefreshRequest { duration: None }
    }
}

/// Converts the SandboxRefreshRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxRefreshRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.duration
                .as_ref()
                .map(|duration| ["duration".to_string(), duration.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxRefreshRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxRefreshRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub duration: Vec<u16>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxRefreshRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "duration" => intermediate_rep.duration.push(
                        <u16 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxRefreshRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxRefreshRequest {
            duration: intermediate_rep.duration.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxRefreshRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxRefreshRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxRefreshRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxRefreshRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxRefreshRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxRefreshRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxRefreshRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxSnapshotRequest {
    /// Optional name for the snapshot template. If a snapshot template with this name already exists, a new build will be assigned to the existing template instead of creating a new one.
    #[serde(rename = "name")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl SandboxSnapshotRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> SandboxSnapshotRequest {
        SandboxSnapshotRequest { name: None }
    }
}

/// Converts the SandboxSnapshotRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxSnapshotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.name
                .as_ref()
                .map(|name| ["name".to_string(), name.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxSnapshotRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxSnapshotRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub name: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxSnapshotRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "name" => intermediate_rep.name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxSnapshotRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxSnapshotRequest {
            name: intermediate_rep.name.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxSnapshotRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxSnapshotRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxSnapshotRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxSnapshotRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxSnapshotRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxSnapshotRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxSnapshotRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// State of the sandbox
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum SandboxState {
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "paused")]
    Paused,
}

impl validator::Validate for SandboxState {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for SandboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            SandboxState::Running => write!(f, "running"),
            SandboxState::Paused => write!(f, "paused"),
        }
    }
}

impl std::str::FromStr for SandboxState {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "running" => std::result::Result::Ok(SandboxState::Running),
            "paused" => std::result::Result::Ok(SandboxState::Paused),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxTimeoutRequest {
    /// Timeout in seconds from the current time after which the sandbox should expire
    #[serde(rename = "timeout")]
    #[validate(range(min = 0u32))]
    pub timeout: u32,
}

impl SandboxTimeoutRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(timeout: u32) -> SandboxTimeoutRequest {
        SandboxTimeoutRequest { timeout }
    }
}

/// Converts the SandboxTimeoutRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxTimeoutRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> =
            vec![Some("timeout".to_string()), Some(self.timeout.to_string())];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxTimeoutRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxTimeoutRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub timeout: Vec<u32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxTimeoutRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxTimeoutRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxTimeoutRequest {
            timeout: intermediate_rep
                .timeout
                .into_iter()
                .next()
                .ok_or_else(|| "timeout missing in SandboxTimeoutRequest".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxTimeoutRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxTimeoutRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxTimeoutRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxTimeoutRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxTimeoutRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxTimeoutRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxTimeoutRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Host-measured cumulative resource usage of one sandbox.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsage {
    #[serde(rename = "sandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    pub sandbox_id: String,

    /// Metering schema version (1).
    #[serde(rename = "meterVersion")]
    pub meter_version: i32,

    /// Meter incarnation. Counters are comparable only within one generation; a change means the node lost its counters (crash without a checkpoint) and the consumer must treat the period as discontinuous.
    #[serde(rename = "meterGeneration")]
    pub meter_generation: i64,

    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "state")]
    #[validate(custom(function = "check_xss_string"))]
    pub state: String,

    #[serde(rename = "startedAt")]
    pub started_at: chrono::DateTime<chrono::Utc>,

    #[serde(rename = "sampledAt")]
    pub sampled_at: chrono::DateTime<chrono::Utc>,

    #[serde(rename = "terminatedAt")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminated_at: Option<Nullable<chrono::DateTime<chrono::Utc>>>,

    /// Wall-clock milliseconds the sandbox has run; paused time is excluded.
    #[serde(rename = "runningMs")]
    pub running_ms: i64,

    #[serde(rename = "vcpuCount")]
    pub vcpu_count: i32,

    #[serde(rename = "configuredMemoryMib")]
    pub configured_memory_mib: i32,

    #[serde(rename = "cpu")]
    #[validate(nested)]
    pub cpu: models::SandboxUsageCpu,

    #[serde(rename = "memory")]
    #[validate(nested)]
    pub memory: models::SandboxUsageMemory,

    #[serde(rename = "sampling")]
    #[validate(nested)]
    pub sampling: models::SandboxUsageSampling,
}

impl SandboxUsage {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        sandbox_id: String,
        meter_version: i32,
        meter_generation: i64,
        state: String,
        started_at: chrono::DateTime<chrono::Utc>,
        sampled_at: chrono::DateTime<chrono::Utc>,
        running_ms: i64,
        vcpu_count: i32,
        configured_memory_mib: i32,
        cpu: models::SandboxUsageCpu,
        memory: models::SandboxUsageMemory,
        sampling: models::SandboxUsageSampling,
    ) -> SandboxUsage {
        SandboxUsage {
            sandbox_id,
            meter_version,
            meter_generation,
            state,
            started_at,
            sampled_at,
            terminated_at: None,
            running_ms,
            vcpu_count,
            configured_memory_mib,
            cpu,
            memory,
            sampling,
        }
    }
}

/// Converts the SandboxUsage value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("sandboxID".to_string()),
            Some(self.sandbox_id.to_string()),
            Some("meterVersion".to_string()),
            Some(self.meter_version.to_string()),
            Some("meterGeneration".to_string()),
            Some(self.meter_generation.to_string()),
            Some("state".to_string()),
            Some(self.state.to_string()),
            // Skipping startedAt in query parameter serialization

            // Skipping sampledAt in query parameter serialization

            // Skipping terminatedAt in query parameter serialization
            Some("runningMs".to_string()),
            Some(self.running_ms.to_string()),
            Some("vcpuCount".to_string()),
            Some(self.vcpu_count.to_string()),
            Some("configuredMemoryMib".to_string()),
            Some(self.configured_memory_mib.to_string()),
            // Skipping cpu in query parameter serialization

            // Skipping memory in query parameter serialization

            // Skipping sampling in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsage value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsage {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub sandbox_id: Vec<String>,
            pub meter_version: Vec<i32>,
            pub meter_generation: Vec<i64>,
            pub state: Vec<String>,
            pub started_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub sampled_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub terminated_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub running_ms: Vec<i64>,
            pub vcpu_count: Vec<i32>,
            pub configured_memory_mib: Vec<i32>,
            pub cpu: Vec<models::SandboxUsageCpu>,
            pub memory: Vec<models::SandboxUsageMemory>,
            pub sampling: Vec<models::SandboxUsageSampling>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsage".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "sandboxID" => intermediate_rep.sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "meterVersion" => intermediate_rep.meter_version.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "meterGeneration" => intermediate_rep.meter_generation.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "startedAt" => intermediate_rep.started_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sampledAt" => intermediate_rep.sampled_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "terminatedAt" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SandboxUsage"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "runningMs" => intermediate_rep.running_ms.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "vcpuCount" => intermediate_rep.vcpu_count.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "configuredMemoryMib" => intermediate_rep.configured_memory_mib.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpu" => intermediate_rep.cpu.push(
                        <models::SandboxUsageCpu as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memory" => intermediate_rep.memory.push(
                        <models::SandboxUsageMemory as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sampling" => intermediate_rep.sampling.push(
                        <models::SandboxUsageSampling as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxUsage".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsage {
            sandbox_id: intermediate_rep
                .sandbox_id
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxID missing in SandboxUsage".to_string())?,
            meter_version: intermediate_rep
                .meter_version
                .into_iter()
                .next()
                .ok_or_else(|| "meterVersion missing in SandboxUsage".to_string())?,
            meter_generation: intermediate_rep
                .meter_generation
                .into_iter()
                .next()
                .ok_or_else(|| "meterGeneration missing in SandboxUsage".to_string())?,
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in SandboxUsage".to_string())?,
            started_at: intermediate_rep
                .started_at
                .into_iter()
                .next()
                .ok_or_else(|| "startedAt missing in SandboxUsage".to_string())?,
            sampled_at: intermediate_rep
                .sampled_at
                .into_iter()
                .next()
                .ok_or_else(|| "sampledAt missing in SandboxUsage".to_string())?,
            terminated_at: std::result::Result::Err(
                "Nullable types not supported in SandboxUsage".to_string(),
            )?,
            running_ms: intermediate_rep
                .running_ms
                .into_iter()
                .next()
                .ok_or_else(|| "runningMs missing in SandboxUsage".to_string())?,
            vcpu_count: intermediate_rep
                .vcpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "vcpuCount missing in SandboxUsage".to_string())?,
            configured_memory_mib: intermediate_rep
                .configured_memory_mib
                .into_iter()
                .next()
                .ok_or_else(|| "configuredMemoryMib missing in SandboxUsage".to_string())?,
            cpu: intermediate_rep
                .cpu
                .into_iter()
                .next()
                .ok_or_else(|| "cpu missing in SandboxUsage".to_string())?,
            memory: intermediate_rep
                .memory
                .into_iter()
                .next()
                .ok_or_else(|| "memory missing in SandboxUsage".to_string())?,
            sampling: intermediate_rep
                .sampling
                .into_iter()
                .next()
                .ok_or_else(|| "sampling missing in SandboxUsage".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsage> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsage>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsage>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsage - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsage> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsage as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsage - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsageBalloon {
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "policy")]
    #[validate(custom(function = "check_xss_string"))]
    pub policy: String,

    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "mode")]
    #[validate(custom(function = "check_xss_string"))]
    pub mode: String,

    #[serde(rename = "targetMib")]
    pub target_mib: i32,

    #[serde(rename = "observedTargetMib")]
    pub observed_target_mib: i32,

    #[serde(rename = "actualMib")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_mib: Option<Nullable<i32>>,

    #[serde(rename = "statsAvailable")]
    pub stats_available: bool,

    #[serde(rename = "statsAgeMs")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats_age_ms: Option<Nullable<i64>>,
}

impl SandboxUsageBalloon {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        policy: String,
        mode: String,
        target_mib: i32,
        observed_target_mib: i32,
        stats_available: bool,
    ) -> SandboxUsageBalloon {
        SandboxUsageBalloon {
            policy,
            mode,
            target_mib,
            observed_target_mib,
            actual_mib: None,
            stats_available,
            stats_age_ms: None,
        }
    }
}

/// Converts the SandboxUsageBalloon value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsageBalloon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("policy".to_string()),
            Some(self.policy.to_string()),
            Some("mode".to_string()),
            Some(self.mode.to_string()),
            Some("targetMib".to_string()),
            Some(self.target_mib.to_string()),
            Some("observedTargetMib".to_string()),
            Some(self.observed_target_mib.to_string()),
            self.actual_mib.as_ref().map(|actual_mib| {
                [
                    "actualMib".to_string(),
                    actual_mib
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            Some("statsAvailable".to_string()),
            Some(self.stats_available.to_string()),
            self.stats_age_ms.as_ref().map(|stats_age_ms| {
                [
                    "statsAgeMs".to_string(),
                    stats_age_ms
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsageBalloon value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsageBalloon {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub policy: Vec<String>,
            pub mode: Vec<String>,
            pub target_mib: Vec<i32>,
            pub observed_target_mib: Vec<i32>,
            pub actual_mib: Vec<i32>,
            pub stats_available: Vec<bool>,
            pub stats_age_ms: Vec<i64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsageBalloon".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "policy" => intermediate_rep.policy.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "mode" => intermediate_rep.mode.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "targetMib" => intermediate_rep.target_mib.push(<i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "observedTargetMib" => intermediate_rep.observed_target_mib.push(<i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "actualMib" => return std::result::Result::Err("Parsing a nullable type in this style is not supported in SandboxUsageBalloon".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "statsAvailable" => intermediate_rep.stats_available.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "statsAgeMs" => return std::result::Result::Err("Parsing a nullable type in this style is not supported in SandboxUsageBalloon".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxUsageBalloon".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsageBalloon {
            policy: intermediate_rep
                .policy
                .into_iter()
                .next()
                .ok_or_else(|| "policy missing in SandboxUsageBalloon".to_string())?,
            mode: intermediate_rep
                .mode
                .into_iter()
                .next()
                .ok_or_else(|| "mode missing in SandboxUsageBalloon".to_string())?,
            target_mib: intermediate_rep
                .target_mib
                .into_iter()
                .next()
                .ok_or_else(|| "targetMib missing in SandboxUsageBalloon".to_string())?,
            observed_target_mib: intermediate_rep
                .observed_target_mib
                .into_iter()
                .next()
                .ok_or_else(|| "observedTargetMib missing in SandboxUsageBalloon".to_string())?,
            actual_mib: std::result::Result::Err(
                "Nullable types not supported in SandboxUsageBalloon".to_string(),
            )?,
            stats_available: intermediate_rep
                .stats_available
                .into_iter()
                .next()
                .ok_or_else(|| "statsAvailable missing in SandboxUsageBalloon".to_string())?,
            stats_age_ms: std::result::Result::Err(
                "Nullable types not supported in SandboxUsageBalloon".to_string(),
            )?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsageBalloon> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsageBalloon>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsageBalloon>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsageBalloon - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsageBalloon> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsageBalloon as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsageBalloon - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Fresh per-sandbox usage readings for a batch request. `usage` holds one entry per sandbox a reading was produced for, in request order; `missing` lists every requested id without a reading, and `missingReasons` maps each of those ids to a stable reason code.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsageBatch {
    #[serde(rename = "usage")]
    #[validate(nested)]
    pub usage: Vec<models::SandboxUsage>,

    #[serde(rename = "missing")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub missing: Vec<String>,

    /// Why each id in `missing` has no reading. `not_found`: unknown or already-deleted sandbox. `not_running`: paused, pausing, killing, or otherwise not running (paused time is not billed). `unmetered`: running but no live meter (metering disabled, the meter failed to attach, or a capture has it frozen). `error`: an unexpected read failure, logged at warn on the node.
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "missingReasons")]
    #[validate(custom(function = "check_xss_map_string"))]
    pub missing_reasons: std::collections::HashMap<String, String>,
}

impl SandboxUsageBatch {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        usage: Vec<models::SandboxUsage>,
        missing: Vec<String>,
        missing_reasons: std::collections::HashMap<String, String>,
    ) -> SandboxUsageBatch {
        SandboxUsageBatch {
            usage,
            missing,
            missing_reasons,
        }
    }
}

/// Converts the SandboxUsageBatch value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsageBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping usage in query parameter serialization
            Some("missing".to_string()),
            Some(
                self.missing
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            // Skipping missingReasons in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsageBatch value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsageBatch {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub usage: Vec<Vec<models::SandboxUsage>>,
            pub missing: Vec<Vec<String>>,
            pub missing_reasons: Vec<std::collections::HashMap<String, String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsageBatch".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "usage" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in SandboxUsageBatch"
                            .to_string(),
                    ),
                    "missing" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in SandboxUsageBatch"
                            .to_string(),
                    ),
                    "missingReasons" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in SandboxUsageBatch"
                            .to_string(),
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxUsageBatch".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsageBatch {
            usage: intermediate_rep
                .usage
                .into_iter()
                .next()
                .ok_or_else(|| "usage missing in SandboxUsageBatch".to_string())?,
            missing: intermediate_rep
                .missing
                .into_iter()
                .next()
                .ok_or_else(|| "missing missing in SandboxUsageBatch".to_string())?,
            missing_reasons: intermediate_rep
                .missing_reasons
                .into_iter()
                .next()
                .ok_or_else(|| "missingReasons missing in SandboxUsageBatch".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsageBatch> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsageBatch>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsageBatch>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsageBatch - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsageBatch> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsageBatch as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsageBatch - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsageCpu {
    /// Host CPU time consumed by the VMM process (user + system).
    #[serde(rename = "usageUsec")]
    pub usage_usec: i64,

    #[serde(rename = "userUsec")]
    pub user_usec: i64,

    #[serde(rename = "systemUsec")]
    pub system_usec: i64,

    /// Time the guest itself executed (informational).
    #[serde(rename = "guestUsec")]
    pub guest_usec: i64,
}

impl SandboxUsageCpu {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        usage_usec: i64,
        user_usec: i64,
        system_usec: i64,
        guest_usec: i64,
    ) -> SandboxUsageCpu {
        SandboxUsageCpu {
            usage_usec,
            user_usec,
            system_usec,
            guest_usec,
        }
    }
}

/// Converts the SandboxUsageCpu value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsageCpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("usageUsec".to_string()),
            Some(self.usage_usec.to_string()),
            Some("userUsec".to_string()),
            Some(self.user_usec.to_string()),
            Some("systemUsec".to_string()),
            Some(self.system_usec.to_string()),
            Some("guestUsec".to_string()),
            Some(self.guest_usec.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsageCpu value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsageCpu {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub usage_usec: Vec<i64>,
            pub user_usec: Vec<i64>,
            pub system_usec: Vec<i64>,
            pub guest_usec: Vec<i64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsageCpu".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "usageUsec" => intermediate_rep.usage_usec.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "userUsec" => intermediate_rep.user_usec.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "systemUsec" => intermediate_rep.system_usec.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "guestUsec" => intermediate_rep.guest_usec.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxUsageCpu".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsageCpu {
            usage_usec: intermediate_rep
                .usage_usec
                .into_iter()
                .next()
                .ok_or_else(|| "usageUsec missing in SandboxUsageCpu".to_string())?,
            user_usec: intermediate_rep
                .user_usec
                .into_iter()
                .next()
                .ok_or_else(|| "userUsec missing in SandboxUsageCpu".to_string())?,
            system_usec: intermediate_rep
                .system_usec
                .into_iter()
                .next()
                .ok_or_else(|| "systemUsec missing in SandboxUsageCpu".to_string())?,
            guest_usec: intermediate_rep
                .guest_usec
                .into_iter()
                .next()
                .ok_or_else(|| "guestUsec missing in SandboxUsageCpu".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsageCpu> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsageCpu>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsageCpu>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsageCpu - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsageCpu> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsageCpu as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsageCpu - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsageMemory {
    /// VmRSS + VmSwap of the VMM process, including shared image pages.
    #[serde(rename = "residentBytes")]
    pub resident_bytes: i64,

    #[serde(rename = "anonBytes")]
    pub anon_bytes: i64,

    #[serde(rename = "fileBytes")]
    pub file_bytes: i64,

    #[serde(rename = "shmemBytes")]
    pub shmem_bytes: i64,

    #[serde(rename = "swapBytes")]
    pub swap_bytes: i64,

    /// anon + shmem + swap; the marginal, non-shared host memory.
    #[serde(rename = "privateBytes")]
    pub private_bytes: i64,

    #[serde(rename = "peakResidentBytes")]
    pub peak_resident_bytes: i64,

    /// Raw VmHWM of the VMM process (informational).
    #[serde(rename = "highWaterBytes")]
    pub high_water_bytes: i64,

    /// Decimal string; the value can exceed 64 bits.
    #[serde(rename = "residentByteSeconds")]
    #[validate(custom(function = "check_xss_string"))]
    pub resident_byte_seconds: String,

    /// Decimal string; the value can exceed 64 bits.
    #[serde(rename = "privateByteSeconds")]
    #[validate(custom(function = "check_xss_string"))]
    pub private_byte_seconds: String,

    #[serde(rename = "balloon")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balloon: Option<models::SandboxUsageBalloon>,
}

impl SandboxUsageMemory {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        resident_bytes: i64,
        anon_bytes: i64,
        file_bytes: i64,
        shmem_bytes: i64,
        swap_bytes: i64,
        private_bytes: i64,
        peak_resident_bytes: i64,
        high_water_bytes: i64,
        resident_byte_seconds: String,
        private_byte_seconds: String,
    ) -> SandboxUsageMemory {
        SandboxUsageMemory {
            resident_bytes,
            anon_bytes,
            file_bytes,
            shmem_bytes,
            swap_bytes,
            private_bytes,
            peak_resident_bytes,
            high_water_bytes,
            resident_byte_seconds,
            private_byte_seconds,
            balloon: None,
        }
    }
}

/// Converts the SandboxUsageMemory value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsageMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("residentBytes".to_string()),
            Some(self.resident_bytes.to_string()),
            Some("anonBytes".to_string()),
            Some(self.anon_bytes.to_string()),
            Some("fileBytes".to_string()),
            Some(self.file_bytes.to_string()),
            Some("shmemBytes".to_string()),
            Some(self.shmem_bytes.to_string()),
            Some("swapBytes".to_string()),
            Some(self.swap_bytes.to_string()),
            Some("privateBytes".to_string()),
            Some(self.private_bytes.to_string()),
            Some("peakResidentBytes".to_string()),
            Some(self.peak_resident_bytes.to_string()),
            Some("highWaterBytes".to_string()),
            Some(self.high_water_bytes.to_string()),
            Some("residentByteSeconds".to_string()),
            Some(self.resident_byte_seconds.to_string()),
            Some("privateByteSeconds".to_string()),
            Some(self.private_byte_seconds.to_string()),
            // Skipping balloon in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsageMemory value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsageMemory {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub resident_bytes: Vec<i64>,
            pub anon_bytes: Vec<i64>,
            pub file_bytes: Vec<i64>,
            pub shmem_bytes: Vec<i64>,
            pub swap_bytes: Vec<i64>,
            pub private_bytes: Vec<i64>,
            pub peak_resident_bytes: Vec<i64>,
            pub high_water_bytes: Vec<i64>,
            pub resident_byte_seconds: Vec<String>,
            pub private_byte_seconds: Vec<String>,
            pub balloon: Vec<models::SandboxUsageBalloon>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsageMemory".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "residentBytes" => intermediate_rep.resident_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "anonBytes" => intermediate_rep.anon_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "fileBytes" => intermediate_rep.file_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "shmemBytes" => intermediate_rep.shmem_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "swapBytes" => intermediate_rep.swap_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "privateBytes" => intermediate_rep.private_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "peakResidentBytes" => intermediate_rep.peak_resident_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "highWaterBytes" => intermediate_rep.high_water_bytes.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "residentByteSeconds" => intermediate_rep.resident_byte_seconds.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "privateByteSeconds" => intermediate_rep.private_byte_seconds.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "balloon" => intermediate_rep.balloon.push(
                        <models::SandboxUsageBalloon as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxUsageMemory".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsageMemory {
            resident_bytes: intermediate_rep
                .resident_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "residentBytes missing in SandboxUsageMemory".to_string())?,
            anon_bytes: intermediate_rep
                .anon_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "anonBytes missing in SandboxUsageMemory".to_string())?,
            file_bytes: intermediate_rep
                .file_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "fileBytes missing in SandboxUsageMemory".to_string())?,
            shmem_bytes: intermediate_rep
                .shmem_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "shmemBytes missing in SandboxUsageMemory".to_string())?,
            swap_bytes: intermediate_rep
                .swap_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "swapBytes missing in SandboxUsageMemory".to_string())?,
            private_bytes: intermediate_rep
                .private_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "privateBytes missing in SandboxUsageMemory".to_string())?,
            peak_resident_bytes: intermediate_rep
                .peak_resident_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "peakResidentBytes missing in SandboxUsageMemory".to_string())?,
            high_water_bytes: intermediate_rep
                .high_water_bytes
                .into_iter()
                .next()
                .ok_or_else(|| "highWaterBytes missing in SandboxUsageMemory".to_string())?,
            resident_byte_seconds: intermediate_rep
                .resident_byte_seconds
                .into_iter()
                .next()
                .ok_or_else(|| "residentByteSeconds missing in SandboxUsageMemory".to_string())?,
            private_byte_seconds: intermediate_rep
                .private_byte_seconds
                .into_iter()
                .next()
                .ok_or_else(|| "privateByteSeconds missing in SandboxUsageMemory".to_string())?,
            balloon: intermediate_rep.balloon.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsageMemory> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsageMemory>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsageMemory>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsageMemory - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsageMemory> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsageMemory as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsageMemory - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxUsageSampling {
    #[serde(rename = "intervalMs")]
    pub interval_ms: i32,

    #[serde(rename = "samples")]
    pub samples: i64,

    #[serde(rename = "failedSamples")]
    pub failed_samples: i64,

    #[serde(rename = "lateSamples")]
    pub late_samples: i64,

    #[serde(rename = "maxGapMs")]
    pub max_gap_ms: i64,

    #[serde(rename = "degraded")]
    pub degraded: bool,
}

impl SandboxUsageSampling {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        interval_ms: i32,
        samples: i64,
        failed_samples: i64,
        late_samples: i64,
        max_gap_ms: i64,
        degraded: bool,
    ) -> SandboxUsageSampling {
        SandboxUsageSampling {
            interval_ms,
            samples,
            failed_samples,
            late_samples,
            max_gap_ms,
            degraded,
        }
    }
}

/// Converts the SandboxUsageSampling value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxUsageSampling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("intervalMs".to_string()),
            Some(self.interval_ms.to_string()),
            Some("samples".to_string()),
            Some(self.samples.to_string()),
            Some("failedSamples".to_string()),
            Some(self.failed_samples.to_string()),
            Some("lateSamples".to_string()),
            Some(self.late_samples.to_string()),
            Some("maxGapMs".to_string()),
            Some(self.max_gap_ms.to_string()),
            Some("degraded".to_string()),
            Some(self.degraded.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxUsageSampling value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxUsageSampling {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub interval_ms: Vec<i32>,
            pub samples: Vec<i64>,
            pub failed_samples: Vec<i64>,
            pub late_samples: Vec<i64>,
            pub max_gap_ms: Vec<i64>,
            pub degraded: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxUsageSampling".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "intervalMs" => intermediate_rep.interval_ms.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "samples" => intermediate_rep.samples.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "failedSamples" => intermediate_rep.failed_samples.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "lateSamples" => intermediate_rep.late_samples.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "maxGapMs" => intermediate_rep.max_gap_ms.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "degraded" => intermediate_rep.degraded.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxUsageSampling".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxUsageSampling {
            interval_ms: intermediate_rep
                .interval_ms
                .into_iter()
                .next()
                .ok_or_else(|| "intervalMs missing in SandboxUsageSampling".to_string())?,
            samples: intermediate_rep
                .samples
                .into_iter()
                .next()
                .ok_or_else(|| "samples missing in SandboxUsageSampling".to_string())?,
            failed_samples: intermediate_rep
                .failed_samples
                .into_iter()
                .next()
                .ok_or_else(|| "failedSamples missing in SandboxUsageSampling".to_string())?,
            late_samples: intermediate_rep
                .late_samples
                .into_iter()
                .next()
                .ok_or_else(|| "lateSamples missing in SandboxUsageSampling".to_string())?,
            max_gap_ms: intermediate_rep
                .max_gap_ms
                .into_iter()
                .next()
                .ok_or_else(|| "maxGapMs missing in SandboxUsageSampling".to_string())?,
            degraded: intermediate_rep
                .degraded
                .into_iter()
                .next()
                .ok_or_else(|| "degraded missing in SandboxUsageSampling".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxUsageSampling> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxUsageSampling>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxUsageSampling>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxUsageSampling - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxUsageSampling> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxUsageSampling as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxUsageSampling - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxVolumeMount {
    /// Name of the volume
    #[serde(rename = "name")]
    #[validate(custom(function = "check_xss_string"))]
    pub name: String,

    /// Path of the volume
    #[serde(rename = "path")]
    #[validate(custom(function = "check_xss_string"))]
    pub path: String,
}

impl SandboxVolumeMount {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(name: String, path: String) -> SandboxVolumeMount {
        SandboxVolumeMount { name, path }
    }
}

/// Converts the SandboxVolumeMount value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxVolumeMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("name".to_string()),
            Some(self.name.to_string()),
            Some("path".to_string()),
            Some(self.path.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxVolumeMount value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxVolumeMount {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub name: Vec<String>,
            pub path: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxVolumeMount".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "name" => intermediate_rep.name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "path" => intermediate_rep.path.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SandboxVolumeMount".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxVolumeMount {
            name: intermediate_rep
                .name
                .into_iter()
                .next()
                .ok_or_else(|| "name missing in SandboxVolumeMount".to_string())?,
            path: intermediate_rep
                .path
                .into_iter()
                .next()
                .ok_or_else(|| "path missing in SandboxVolumeMount".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxVolumeMount> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxVolumeMount>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxVolumeMount>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxVolumeMount - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxVolumeMount> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxVolumeMount as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxVolumeMount - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SandboxesWithMetrics {
    #[serde(rename = "sandboxes")]
    #[validate(custom(function = "check_xss_map_nested"))]
    pub sandboxes: std::collections::HashMap<String, models::SandboxMetric>,
}

impl SandboxesWithMetrics {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        sandboxes: std::collections::HashMap<String, models::SandboxMetric>,
    ) -> SandboxesWithMetrics {
        SandboxesWithMetrics { sandboxes }
    }
}

/// Converts the SandboxesWithMetrics value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SandboxesWithMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping sandboxes in query parameter serialization
            // Skipping sandboxes in query parameter serialization

        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SandboxesWithMetrics value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SandboxesWithMetrics {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub sandboxes: Vec<std::collections::HashMap<String, models::SandboxMetric>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SandboxesWithMetrics".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "sandboxes" => return std::result::Result::Err("Parsing a container in this style is not supported in SandboxesWithMetrics".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing SandboxesWithMetrics".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SandboxesWithMetrics {
            sandboxes: intermediate_rep
                .sandboxes
                .into_iter()
                .next()
                .ok_or_else(|| "sandboxes missing in SandboxesWithMetrics".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SandboxesWithMetrics> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SandboxesWithMetrics>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SandboxesWithMetrics>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SandboxesWithMetrics - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SandboxesWithMetrics> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SandboxesWithMetrics as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SandboxesWithMetrics - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct SnapshotInfo {
    /// The actual snapshot ID (stable identifier). Always contains the raw snapshot UUID, never an alias.
    #[serde(rename = "snapshotID")]
    #[validate(custom(function = "check_xss_string"))]
    pub snapshot_id: String,

    /// User-provided aliases for the snapshot. Empty if no alias was assigned during snapshot creation.
    #[serde(rename = "names")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub names: Vec<String>,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    pub cpu_count: u32,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    pub memory_mb: u32,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    pub disk_size_mb: u32,

    /// Time when the snapshot was created
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Time when the snapshot was last updated
    #[serde(rename = "updatedAt")]
    pub updated_at: chrono::DateTime<chrono::Utc>,

    /// OverlayBD-native OCI image reference for the snapshot rootfs when source-registry image publication was enabled and succeeded. Omitted when no rootfs image was published.
    #[serde(rename = "imageRef")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_ref: Option<String>,

    /// Opaque identity of the snapshot repository this record was read from, rendered as `<backend>:<locator>` (for example `posix:/srv/snapshots` or `oss:bucket/prefix`). Today each node uses the single repository from its configuration, and a snapshot is only resolvable on a node whose configured repository matches this value. Omitted when the configured repository cannot be identified.
    #[serde(rename = "repository")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,

    /// ID of the sandbox this snapshot was captured from. Omitted for template snapshots and any record that was not produced by a sandbox capture.
    #[serde(rename = "sourceSandboxID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sandbox_id: Option<String>,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::SnapshotStatus,

    /// Why snapshot publication failed. Present only when `status` is `failed`; omitted otherwise.
    #[serde(rename = "error")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Guest kernel release (`uname -r`) recorded when the snapshot was captured. Null when not recorded, for example for snapshots captured before kernel identity was recorded.
    #[serde(rename = "kernelVersion")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_version: Option<Nullable<String>>,

    /// Installed-kernel key (`<deps>/kernel/<key>/vmlinux.bin`) of the guest kernel. Null when unknown, or when the kernel came from an explicit `[kernel] image_path`.
    #[serde(rename = "kernelDepsVersion")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_deps_version: Option<Nullable<String>>,

    /// `sha256:` digest of the guest kernel image recorded when the snapshot was captured. Null when unknown.
    #[serde(rename = "kernelImageDigest")]
    #[validate(
            regex(path = *RE_SNAPSHOTINFO_KERNEL_IMAGE_DIGEST),
    )]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_image_digest: Option<Nullable<String>>,

    /// Whether the snapshot's guest kernel is the node's current default kernel. `false` marks a snapshot that keeps its captured kernel on restore. Null when the recorded identity cannot be compared.
    #[serde(rename = "kernelIsDefault")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_is_default: Option<Nullable<bool>>,

    #[serde(rename = "buildSource")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_source: Option<Nullable<models::TemplateBuildSourceInfo>>,

    /// Bytes of the snapshot's files uploaded to the repository so far. Reported for a publication this node ran since it started, while `status` is `publishing` and, for a while, after it ended; omitted otherwise. Moves only as bytes are handed to the repository, so a value that stops changing means the upload stopped.
    #[serde(rename = "bytesUploaded")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_uploaded: Option<i64>,

    /// Bytes of the snapshot's files queued for upload so far. It grows as each file is prepared (layers are hashed or recontainerized first), so it is the total only once `status` is `ready`.
    #[serde(rename = "bytesTotal")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<i64>,
}

lazy_static::lazy_static! {
    static ref RE_SNAPSHOTINFO_KERNEL_IMAGE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}

impl SnapshotInfo {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        snapshot_id: String,
        names: Vec<String>,
        cpu_count: u32,
        memory_mb: u32,
        disk_size_mb: u32,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
        status: models::SnapshotStatus,
    ) -> SnapshotInfo {
        SnapshotInfo {
            snapshot_id,
            names,
            cpu_count,
            memory_mb,
            disk_size_mb,
            created_at,
            updated_at,
            image_ref: None,
            repository: None,
            source_sandbox_id: None,
            status,
            error: None,
            kernel_version: None,
            kernel_deps_version: None,
            kernel_image_digest: None,
            kernel_is_default: None,
            build_source: None,
            bytes_uploaded: None,
            bytes_total: None,
        }
    }
}

/// Converts the SnapshotInfo value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for SnapshotInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("snapshotID".to_string()),
            Some(self.snapshot_id.to_string()),
            Some("names".to_string()),
            Some(
                self.names
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memoryMB".to_string()),
            Some(self.memory_mb.to_string()),
            Some("diskSizeMB".to_string()),
            Some(self.disk_size_mb.to_string()),
            // Skipping createdAt in query parameter serialization

            // Skipping updatedAt in query parameter serialization
            self.image_ref
                .as_ref()
                .map(|image_ref| ["imageRef".to_string(), image_ref.to_string()].join(",")),
            self.repository
                .as_ref()
                .map(|repository| ["repository".to_string(), repository.to_string()].join(",")),
            self.source_sandbox_id.as_ref().map(|source_sandbox_id| {
                ["sourceSandboxID".to_string(), source_sandbox_id.to_string()].join(",")
            }),
            // Skipping status in query parameter serialization
            self.error
                .as_ref()
                .map(|error| ["error".to_string(), error.to_string()].join(",")),
            self.kernel_version.as_ref().map(|kernel_version| {
                [
                    "kernelVersion".to_string(),
                    kernel_version
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            self.kernel_deps_version
                .as_ref()
                .map(|kernel_deps_version| {
                    [
                        "kernelDepsVersion".to_string(),
                        kernel_deps_version
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.kernel_image_digest
                .as_ref()
                .map(|kernel_image_digest| {
                    [
                        "kernelImageDigest".to_string(),
                        kernel_image_digest
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.kernel_is_default.as_ref().map(|kernel_is_default| {
                [
                    "kernelIsDefault".to_string(),
                    kernel_is_default
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            // Skipping buildSource in query parameter serialization
            self.bytes_uploaded.as_ref().map(|bytes_uploaded| {
                ["bytesUploaded".to_string(), bytes_uploaded.to_string()].join(",")
            }),
            self.bytes_total
                .as_ref()
                .map(|bytes_total| ["bytesTotal".to_string(), bytes_total.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a SnapshotInfo value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for SnapshotInfo {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub snapshot_id: Vec<String>,
            pub names: Vec<Vec<String>>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub created_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub updated_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub image_ref: Vec<String>,
            pub repository: Vec<String>,
            pub source_sandbox_id: Vec<String>,
            pub status: Vec<models::SnapshotStatus>,
            pub error: Vec<String>,
            pub kernel_version: Vec<String>,
            pub kernel_deps_version: Vec<String>,
            pub kernel_image_digest: Vec<String>,
            pub kernel_is_default: Vec<bool>,
            pub build_source: Vec<models::TemplateBuildSourceInfo>,
            pub bytes_uploaded: Vec<i64>,
            pub bytes_total: Vec<i64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing SnapshotInfo".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "snapshotID" => intermediate_rep.snapshot_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "names" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in SnapshotInfo"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createdAt" => intermediate_rep.created_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "updatedAt" => intermediate_rep.updated_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "imageRef" => intermediate_rep.image_ref.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "repository" => intermediate_rep.repository.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sourceSandboxID" => intermediate_rep.source_sandbox_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::SnapshotStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "error" => intermediate_rep.error.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "kernelVersion" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SnapshotInfo"
                            .to_string(),
                    ),
                    "kernelDepsVersion" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SnapshotInfo"
                            .to_string(),
                    ),
                    "kernelImageDigest" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SnapshotInfo"
                            .to_string(),
                    ),
                    "kernelIsDefault" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SnapshotInfo"
                            .to_string(),
                    ),
                    "buildSource" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in SnapshotInfo"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesUploaded" => intermediate_rep.bytes_uploaded.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesTotal" => intermediate_rep.bytes_total.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing SnapshotInfo".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(SnapshotInfo {
            snapshot_id: intermediate_rep
                .snapshot_id
                .into_iter()
                .next()
                .ok_or_else(|| "snapshotID missing in SnapshotInfo".to_string())?,
            names: intermediate_rep
                .names
                .into_iter()
                .next()
                .ok_or_else(|| "names missing in SnapshotInfo".to_string())?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in SnapshotInfo".to_string())?,
            memory_mb: intermediate_rep
                .memory_mb
                .into_iter()
                .next()
                .ok_or_else(|| "memoryMB missing in SnapshotInfo".to_string())?,
            disk_size_mb: intermediate_rep
                .disk_size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "diskSizeMB missing in SnapshotInfo".to_string())?,
            created_at: intermediate_rep
                .created_at
                .into_iter()
                .next()
                .ok_or_else(|| "createdAt missing in SnapshotInfo".to_string())?,
            updated_at: intermediate_rep
                .updated_at
                .into_iter()
                .next()
                .ok_or_else(|| "updatedAt missing in SnapshotInfo".to_string())?,
            image_ref: intermediate_rep.image_ref.into_iter().next(),
            repository: intermediate_rep.repository.into_iter().next(),
            source_sandbox_id: intermediate_rep.source_sandbox_id.into_iter().next(),
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in SnapshotInfo".to_string())?,
            error: intermediate_rep.error.into_iter().next(),
            kernel_version: std::result::Result::Err(
                "Nullable types not supported in SnapshotInfo".to_string(),
            )?,
            kernel_deps_version: std::result::Result::Err(
                "Nullable types not supported in SnapshotInfo".to_string(),
            )?,
            kernel_image_digest: std::result::Result::Err(
                "Nullable types not supported in SnapshotInfo".to_string(),
            )?,
            kernel_is_default: std::result::Result::Err(
                "Nullable types not supported in SnapshotInfo".to_string(),
            )?,
            build_source: std::result::Result::Err(
                "Nullable types not supported in SnapshotInfo".to_string(),
            )?,
            bytes_uploaded: intermediate_rep.bytes_uploaded.into_iter().next(),
            bytes_total: intermediate_rep.bytes_total.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<SnapshotInfo> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<SnapshotInfo>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<SnapshotInfo>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for SnapshotInfo - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<SnapshotInfo> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <SnapshotInfo as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into SnapshotInfo - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Publication state of a snapshot. `POST /sandboxes/{sandboxID}/snapshots` returns as soon as the durable record exists, with `publishing`; poll `GET /snapshots/{snapshotID}` until it becomes `ready` (launchable) or `failed` (see `error`). Snapshots committed before publication was tracked report `ready`.
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum SnapshotStatus {
    #[serde(rename = "publishing")]
    Publishing,
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "failed")]
    Failed,
}

impl validator::Validate for SnapshotStatus {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for SnapshotStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            SnapshotStatus::Publishing => write!(f, "publishing"),
            SnapshotStatus::Ready => write!(f, "ready"),
            SnapshotStatus::Failed => write!(f, "failed"),
        }
    }
}

impl std::str::FromStr for SnapshotStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "publishing" => std::result::Result::Ok(SnapshotStatus::Publishing),
            "ready" => std::result::Result::Ok(SnapshotStatus::Ready),
            "failed" => std::result::Result::Ok(SnapshotStatus::Failed),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct StorageGcReport {
    /// Managed-layer objects still referenced by live records or aliases.
    #[serde(rename = "markedLayers")]
    pub marked_layers: u64,

    /// Managed-layer objects found unreferenced during this pass.
    #[serde(rename = "unreferencedLayers")]
    pub unreferenced_layers: u64,

    /// Managed-layer objects deleted this pass; with `dryRun`, the count that would have been deleted.
    #[serde(rename = "deletedLayers")]
    pub deleted_layers: u64,

    /// Volume records deleted this pass; with `dryRun`, the count that would have been deleted.
    #[serde(rename = "deletedVolumes")]
    pub deleted_volumes: u64,

    /// Bytes of managed-layer objects freed this pass.
    #[serde(rename = "bytesFreed")]
    pub bytes_freed: u64,

    /// Whether this run held the store-wide garbage-collection lease. `false` means another runner's lease is live and nothing was marked or deleted.
    #[serde(rename = "leaseHeld")]
    pub lease_held: bool,
}

impl StorageGcReport {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        marked_layers: u64,
        unreferenced_layers: u64,
        deleted_layers: u64,
        deleted_volumes: u64,
        bytes_freed: u64,
        lease_held: bool,
    ) -> StorageGcReport {
        StorageGcReport {
            marked_layers,
            unreferenced_layers,
            deleted_layers,
            deleted_volumes,
            bytes_freed,
            lease_held,
        }
    }
}

/// Converts the StorageGcReport value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for StorageGcReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("markedLayers".to_string()),
            Some(self.marked_layers.to_string()),
            Some("unreferencedLayers".to_string()),
            Some(self.unreferenced_layers.to_string()),
            Some("deletedLayers".to_string()),
            Some(self.deleted_layers.to_string()),
            Some("deletedVolumes".to_string()),
            Some(self.deleted_volumes.to_string()),
            Some("bytesFreed".to_string()),
            Some(self.bytes_freed.to_string()),
            Some("leaseHeld".to_string()),
            Some(self.lease_held.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a StorageGcReport value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for StorageGcReport {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub marked_layers: Vec<u64>,
            pub unreferenced_layers: Vec<u64>,
            pub deleted_layers: Vec<u64>,
            pub deleted_volumes: Vec<u64>,
            pub bytes_freed: Vec<u64>,
            pub lease_held: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing StorageGcReport".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "markedLayers" => intermediate_rep.marked_layers.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "unreferencedLayers" => intermediate_rep.unreferenced_layers.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "deletedLayers" => intermediate_rep.deleted_layers.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "deletedVolumes" => intermediate_rep.deleted_volumes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesFreed" => intermediate_rep.bytes_freed.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "leaseHeld" => intermediate_rep.lease_held.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing StorageGcReport".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(StorageGcReport {
            marked_layers: intermediate_rep
                .marked_layers
                .into_iter()
                .next()
                .ok_or_else(|| "markedLayers missing in StorageGcReport".to_string())?,
            unreferenced_layers: intermediate_rep
                .unreferenced_layers
                .into_iter()
                .next()
                .ok_or_else(|| "unreferencedLayers missing in StorageGcReport".to_string())?,
            deleted_layers: intermediate_rep
                .deleted_layers
                .into_iter()
                .next()
                .ok_or_else(|| "deletedLayers missing in StorageGcReport".to_string())?,
            deleted_volumes: intermediate_rep
                .deleted_volumes
                .into_iter()
                .next()
                .ok_or_else(|| "deletedVolumes missing in StorageGcReport".to_string())?,
            bytes_freed: intermediate_rep
                .bytes_freed
                .into_iter()
                .next()
                .ok_or_else(|| "bytesFreed missing in StorageGcReport".to_string())?,
            lease_held: intermediate_rep
                .lease_held
                .into_iter()
                .next()
                .ok_or_else(|| "leaseHeld missing in StorageGcReport".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<StorageGcReport> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<StorageGcReport>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<StorageGcReport>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for StorageGcReport - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<StorageGcReport> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <StorageGcReport as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into StorageGcReport - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct StorageGcRequest {
    /// Seconds an object must have remained unreferenced before it may be deleted.
    #[serde(rename = "graceSecs")]
    pub grace_secs: u64,

    /// Report what garbage collection would delete without deleting anything.
    #[serde(rename = "dryRun")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
}

impl StorageGcRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(grace_secs: u64) -> StorageGcRequest {
        StorageGcRequest {
            grace_secs,
            dry_run: Some(false),
        }
    }
}

/// Converts the StorageGcRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for StorageGcRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("graceSecs".to_string()),
            Some(self.grace_secs.to_string()),
            self.dry_run
                .as_ref()
                .map(|dry_run| ["dryRun".to_string(), dry_run.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a StorageGcRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for StorageGcRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub grace_secs: Vec<u64>,
            pub dry_run: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing StorageGcRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "graceSecs" => intermediate_rep.grace_secs.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "dryRun" => intermediate_rep.dry_run.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing StorageGcRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(StorageGcRequest {
            grace_secs: intermediate_rep
                .grace_secs
                .into_iter()
                .next()
                .ok_or_else(|| "graceSecs missing in StorageGcRequest".to_string())?,
            dry_run: intermediate_rep.dry_run.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<StorageGcRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<StorageGcRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<StorageGcRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for StorageGcRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<StorageGcRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <StorageGcRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into StorageGcRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Point-in-time health of the repository object storage. Reported for the node-local primary store, the configured S3-compatible fallback, and the pending publication queue.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct StorageHealth {
    /// Availability of the primary object store. `up` when the last primary operation succeeded, `degraded` when primary reads still succeed but a recent conditional write failed with an availability error, and `down` while the read breaker bypasses the primary. `null` when the backend has no remote object store.
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "primary")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<Nullable<String>>,

    /// Whether an S3-compatible fallback store is configured.
    #[serde(rename = "fallbackConfigured")]
    pub fallback_configured: bool,

    /// Unix milliseconds until which the read breaker bypasses the primary. `null` when the breaker is closed or half-open.
    #[serde(rename = "breakerOpenUntil")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub breaker_open_until: Option<Nullable<u64>>,

    /// Most recent primary failure or conditional-write degradation.
    #[serde(rename = "lastError")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Nullable<String>>,

    /// Number of volume publications waiting to be flushed to the shared store.
    #[serde(rename = "pendingPublishes")]
    #[validate(range(min = 0u64))]
    pub pending_publishes: u64,
}

impl StorageHealth {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(fallback_configured: bool, pending_publishes: u64) -> StorageHealth {
        StorageHealth {
            primary: None,
            fallback_configured,
            breaker_open_until: None,
            last_error: None,
            pending_publishes,
        }
    }
}

/// Converts the StorageHealth value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for StorageHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.primary.as_ref().map(|primary| {
                [
                    "primary".to_string(),
                    primary
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            Some("fallbackConfigured".to_string()),
            Some(self.fallback_configured.to_string()),
            self.breaker_open_until.as_ref().map(|breaker_open_until| {
                [
                    "breakerOpenUntil".to_string(),
                    breaker_open_until
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            self.last_error.as_ref().map(|last_error| {
                [
                    "lastError".to_string(),
                    last_error
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            Some("pendingPublishes".to_string()),
            Some(self.pending_publishes.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a StorageHealth value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for StorageHealth {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub primary: Vec<String>,
            pub fallback_configured: Vec<bool>,
            pub breaker_open_until: Vec<u64>,
            pub last_error: Vec<String>,
            pub pending_publishes: Vec<u64>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing StorageHealth".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "primary" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in StorageHealth"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "fallbackConfigured" => intermediate_rep.fallback_configured.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "breakerOpenUntil" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in StorageHealth"
                            .to_string(),
                    ),
                    "lastError" => return std::result::Result::Err(
                        "Parsing a nullable type in this style is not supported in StorageHealth"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "pendingPublishes" => intermediate_rep.pending_publishes.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing StorageHealth".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(StorageHealth {
            primary: std::result::Result::Err(
                "Nullable types not supported in StorageHealth".to_string(),
            )?,
            fallback_configured: intermediate_rep
                .fallback_configured
                .into_iter()
                .next()
                .ok_or_else(|| "fallbackConfigured missing in StorageHealth".to_string())?,
            breaker_open_until: std::result::Result::Err(
                "Nullable types not supported in StorageHealth".to_string(),
            )?,
            last_error: std::result::Result::Err(
                "Nullable types not supported in StorageHealth".to_string(),
            )?,
            pending_publishes: intermediate_rep
                .pending_publishes
                .into_iter()
                .next()
                .ok_or_else(|| "pendingPublishes missing in StorageHealth".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<StorageHealth> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<StorageHealth>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<StorageHealth>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for StorageHealth - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<StorageHealth> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <StorageHealth as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into StorageHealth - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Template {
    /// Identifier of the template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Identifier of the last successful build for given template
    #[serde(rename = "buildID")]
    #[validate(custom(function = "check_xss_string"))]
    pub build_id: String,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    pub cpu_count: u32,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    pub memory_mb: u32,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    pub disk_size_mb: u32,

    /// Whether the template is public or only accessible by the team
    #[serde(rename = "public")]
    pub public: bool,

    /// Names of the template (namespace/alias format when namespaced)
    #[serde(rename = "names")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub names: Vec<String>,

    /// Time when the template was created
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Time when the template was last updated
    #[serde(rename = "updatedAt")]
    pub updated_at: chrono::DateTime<chrono::Utc>,

    /// Time when the template was last used
    #[serde(rename = "lastSpawnedAt")]
    pub last_spawned_at: Nullable<chrono::DateTime<chrono::Utc>>,

    /// Number of times the template was used
    #[serde(rename = "spawnCount")]
    pub spawn_count: i64,

    /// Number of times the template was built
    #[serde(rename = "buildCount")]
    pub build_count: i32,

    /// Version of the envd running in the sandbox
    #[serde(rename = "envdVersion")]
    #[validate(custom(function = "check_xss_string"))]
    pub envd_version: String,

    #[serde(rename = "buildStatus")]
    #[validate(nested)]
    pub build_status: models::TemplateBuildStatus,

    /// Guest kernel release (`uname -r`) recorded when the template was built. Null for templates built before kernel identity was recorded.
    #[serde(rename = "kernelVersion")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_version: Option<Nullable<String>>,

    /// Installed-kernel key (`<deps>/kernel/<key>/vmlinux.bin`) of the guest kernel the template was built under. Null when unknown, or when the kernel came from an explicit `[kernel] image_path`.
    #[serde(rename = "kernelDepsVersion")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_deps_version: Option<Nullable<String>>,

    /// `sha256:` digest of the guest kernel image the template was built under. Null when unknown.
    #[serde(rename = "kernelImageDigest")]
    #[validate(
            regex(path = *RE_TEMPLATE_KERNEL_IMAGE_DIGEST),
    )]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_image_digest: Option<Nullable<String>>,

    /// Whether the template was built under the node's current default guest kernel. `false` marks a template that keeps its captured kernel until it is rebuilt. Null when the recorded identity cannot be compared.
    #[serde(rename = "kernelIsDefault")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_is_default: Option<Nullable<bool>>,

    #[serde(rename = "buildSource")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_source: Option<Nullable<models::TemplateBuildSourceInfo>>,
}

lazy_static::lazy_static! {
    static ref RE_TEMPLATE_KERNEL_IMAGE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}

impl Template {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        build_id: String,
        cpu_count: u32,
        memory_mb: u32,
        disk_size_mb: u32,
        public: bool,
        names: Vec<String>,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
        last_spawned_at: Nullable<chrono::DateTime<chrono::Utc>>,
        spawn_count: i64,
        build_count: i32,
        envd_version: String,
        build_status: models::TemplateBuildStatus,
    ) -> Template {
        Template {
            template_id,
            build_id,
            cpu_count,
            memory_mb,
            disk_size_mb,
            public,
            names,
            created_at,
            updated_at,
            last_spawned_at,
            spawn_count,
            build_count,
            envd_version,
            build_status,
            kernel_version: None,
            kernel_deps_version: None,
            kernel_image_digest: None,
            kernel_is_default: None,
            build_source: None,
        }
    }
}

/// Converts the Template value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Template {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("buildID".to_string()),
            Some(self.build_id.to_string()),
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memoryMB".to_string()),
            Some(self.memory_mb.to_string()),
            Some("diskSizeMB".to_string()),
            Some(self.disk_size_mb.to_string()),
            Some("public".to_string()),
            Some(self.public.to_string()),
            Some("names".to_string()),
            Some(
                self.names
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            // Skipping createdAt in query parameter serialization

            // Skipping updatedAt in query parameter serialization

            // Skipping lastSpawnedAt in query parameter serialization
            Some("spawnCount".to_string()),
            Some(self.spawn_count.to_string()),
            Some("buildCount".to_string()),
            Some(self.build_count.to_string()),
            Some("envdVersion".to_string()),
            Some(self.envd_version.to_string()),
            // Skipping buildStatus in query parameter serialization
            self.kernel_version.as_ref().map(|kernel_version| {
                [
                    "kernelVersion".to_string(),
                    kernel_version
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            self.kernel_deps_version
                .as_ref()
                .map(|kernel_deps_version| {
                    [
                        "kernelDepsVersion".to_string(),
                        kernel_deps_version
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.kernel_image_digest
                .as_ref()
                .map(|kernel_image_digest| {
                    [
                        "kernelImageDigest".to_string(),
                        kernel_image_digest
                            .as_ref()
                            .map_or("null".to_string(), |x| x.to_string()),
                    ]
                    .join(",")
                }),
            self.kernel_is_default.as_ref().map(|kernel_is_default| {
                [
                    "kernelIsDefault".to_string(),
                    kernel_is_default
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            // Skipping buildSource in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Template value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Template {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub build_id: Vec<String>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub public: Vec<bool>,
            pub names: Vec<Vec<String>>,
            pub created_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub updated_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub last_spawned_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub spawn_count: Vec<i64>,
            pub build_count: Vec<i32>,
            pub envd_version: Vec<String>,
            pub build_status: Vec<models::TemplateBuildStatus>,
            pub kernel_version: Vec<String>,
            pub kernel_deps_version: Vec<String>,
            pub kernel_image_digest: Vec<String>,
            pub kernel_is_default: Vec<bool>,
            pub build_source: Vec<models::TemplateBuildSourceInfo>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Template".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "buildID" => intermediate_rep.build_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "public" => intermediate_rep.public.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "names" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "createdAt" => intermediate_rep.created_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "updatedAt" => intermediate_rep.updated_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "lastSpawnedAt" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "spawnCount" => intermediate_rep.spawn_count.push(
                        <i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "buildCount" => intermediate_rep.build_count.push(
                        <i32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdVersion" => intermediate_rep.envd_version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "buildStatus" => intermediate_rep.build_status.push(
                        <models::TemplateBuildStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    "kernelVersion" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    "kernelDepsVersion" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    "kernelImageDigest" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    "kernelIsDefault" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    "buildSource" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Template"
                                .to_string(),
                        );
                    }
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Template".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Template {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in Template".to_string())?,
            build_id: intermediate_rep
                .build_id
                .into_iter()
                .next()
                .ok_or_else(|| "buildID missing in Template".to_string())?,
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in Template".to_string())?,
            memory_mb: intermediate_rep
                .memory_mb
                .into_iter()
                .next()
                .ok_or_else(|| "memoryMB missing in Template".to_string())?,
            disk_size_mb: intermediate_rep
                .disk_size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "diskSizeMB missing in Template".to_string())?,
            public: intermediate_rep
                .public
                .into_iter()
                .next()
                .ok_or_else(|| "public missing in Template".to_string())?,
            names: intermediate_rep
                .names
                .into_iter()
                .next()
                .ok_or_else(|| "names missing in Template".to_string())?,
            created_at: intermediate_rep
                .created_at
                .into_iter()
                .next()
                .ok_or_else(|| "createdAt missing in Template".to_string())?,
            updated_at: intermediate_rep
                .updated_at
                .into_iter()
                .next()
                .ok_or_else(|| "updatedAt missing in Template".to_string())?,
            last_spawned_at: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
            spawn_count: intermediate_rep
                .spawn_count
                .into_iter()
                .next()
                .ok_or_else(|| "spawnCount missing in Template".to_string())?,
            build_count: intermediate_rep
                .build_count
                .into_iter()
                .next()
                .ok_or_else(|| "buildCount missing in Template".to_string())?,
            envd_version: intermediate_rep
                .envd_version
                .into_iter()
                .next()
                .ok_or_else(|| "envdVersion missing in Template".to_string())?,
            build_status: intermediate_rep
                .build_status
                .into_iter()
                .next()
                .ok_or_else(|| "buildStatus missing in Template".to_string())?,
            kernel_version: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
            kernel_deps_version: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
            kernel_image_digest: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
            kernel_is_default: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
            build_source: std::result::Result::Err(
                "Nullable types not supported in Template".to_string(),
            )?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Template> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Template>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Template>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Template - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Template> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <Template as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into Template - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateAliasResponse {
    /// Identifier of the template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Whether the template is public or only accessible by the team
    #[serde(rename = "public")]
    pub public: bool,
}

impl TemplateAliasResponse {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(template_id: String, public: bool) -> TemplateAliasResponse {
        TemplateAliasResponse {
            template_id,
            public,
        }
    }
}

/// Converts the TemplateAliasResponse value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateAliasResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("public".to_string()),
            Some(self.public.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateAliasResponse value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateAliasResponse {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub public: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateAliasResponse".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "public" => intermediate_rep.public.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateAliasResponse".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateAliasResponse {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in TemplateAliasResponse".to_string())?,
            public: intermediate_rep
                .public
                .into_iter()
                .next()
                .ok_or_else(|| "public missing in TemplateAliasResponse".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateAliasResponse> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateAliasResponse>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateAliasResponse>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateAliasResponse - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateAliasResponse> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateAliasResponse as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateAliasResponse - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuild {
    /// Identifier of the build
    #[serde(rename = "buildID")]
    pub build_id: uuid::Uuid,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::TemplateBuildStatus,

    /// Time when the build was created
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Time when the build was last updated
    #[serde(rename = "updatedAt")]
    pub updated_at: chrono::DateTime<chrono::Utc>,

    /// Time when the build was finished
    #[serde(rename = "finishedAt")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    pub cpu_count: u32,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    pub memory_mb: u32,

    /// Disk size for the sandbox in MiB
    #[serde(rename = "diskSizeMB")]
    #[validate(range(min = 0u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_size_mb: Option<u32>,

    /// Version of the envd running in the sandbox
    #[serde(rename = "envdVersion")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envd_version: Option<String>,
}

impl TemplateBuild {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        build_id: uuid::Uuid,
        status: models::TemplateBuildStatus,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
        cpu_count: u32,
        memory_mb: u32,
    ) -> TemplateBuild {
        TemplateBuild {
            build_id,
            status,
            created_at,
            updated_at,
            finished_at: None,
            cpu_count,
            memory_mb,
            disk_size_mb: None,
            envd_version: None,
        }
    }
}

/// Converts the TemplateBuild value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping buildID in query parameter serialization

            // Skipping status in query parameter serialization

            // Skipping createdAt in query parameter serialization

            // Skipping updatedAt in query parameter serialization

            // Skipping finishedAt in query parameter serialization
            Some("cpuCount".to_string()),
            Some(self.cpu_count.to_string()),
            Some("memoryMB".to_string()),
            Some(self.memory_mb.to_string()),
            self.disk_size_mb
                .as_ref()
                .map(|disk_size_mb| ["diskSizeMB".to_string(), disk_size_mb.to_string()].join(",")),
            self.envd_version.as_ref().map(|envd_version| {
                ["envdVersion".to_string(), envd_version.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuild value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuild {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub build_id: Vec<uuid::Uuid>,
            pub status: Vec<models::TemplateBuildStatus>,
            pub created_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub updated_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub finished_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub disk_size_mb: Vec<u32>,
            pub envd_version: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuild".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "buildID" => intermediate_rep.build_id.push(
                        <uuid::Uuid as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::TemplateBuildStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "createdAt" => intermediate_rep.created_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "updatedAt" => intermediate_rep.updated_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "finishedAt" => intermediate_rep.finished_at.push(
                        <chrono::DateTime<chrono::Utc> as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "diskSizeMB" => intermediate_rep.disk_size_mb.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "envdVersion" => intermediate_rep.envd_version.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateBuild".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuild {
            build_id: intermediate_rep
                .build_id
                .into_iter()
                .next()
                .ok_or_else(|| "buildID missing in TemplateBuild".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in TemplateBuild".to_string())?,
            created_at: intermediate_rep
                .created_at
                .into_iter()
                .next()
                .ok_or_else(|| "createdAt missing in TemplateBuild".to_string())?,
            updated_at: intermediate_rep
                .updated_at
                .into_iter()
                .next()
                .ok_or_else(|| "updatedAt missing in TemplateBuild".to_string())?,
            finished_at: intermediate_rep.finished_at.into_iter().next(),
            cpu_count: intermediate_rep
                .cpu_count
                .into_iter()
                .next()
                .ok_or_else(|| "cpuCount missing in TemplateBuild".to_string())?,
            memory_mb: intermediate_rep
                .memory_mb
                .into_iter()
                .next()
                .ok_or_else(|| "memoryMB missing in TemplateBuild".to_string())?,
            disk_size_mb: intermediate_rep.disk_size_mb.into_iter().next(),
            envd_version: intermediate_rep.envd_version.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuild> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuild>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuild>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuild - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuild> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuild as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuild - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuildInfo {
    /// Deprecated; always empty, use logEntries
    #[serde(rename = "logs")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub logs: Vec<String>,

    /// Build logs structured
    #[serde(rename = "logEntries")]
    #[validate(nested)]
    pub log_entries: Vec<models::BuildLogEntry>,

    /// Identifier of the template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Identifier of the build
    #[serde(rename = "buildID")]
    #[validate(custom(function = "check_xss_string"))]
    pub build_id: String,

    #[serde(rename = "status")]
    #[validate(nested)]
    pub status: models::TemplateBuildStatus,

    #[serde(rename = "reason")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<models::BuildStatusReason>,

    /// AgentENV extension. Published image of a ready imageOnly build, usable as a sandbox image reference.
    #[serde(rename = "imageDigest")]
    #[validate(
            regex(path = *RE_TEMPLATEBUILDINFO_IMAGE_DIGEST),
          custom(function = "check_xss_string"),
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,
}

lazy_static::lazy_static! {
    static ref RE_TEMPLATEBUILDINFO_IMAGE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}

impl TemplateBuildInfo {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        logs: Vec<String>,
        log_entries: Vec<models::BuildLogEntry>,
        template_id: String,
        build_id: String,
        status: models::TemplateBuildStatus,
    ) -> TemplateBuildInfo {
        TemplateBuildInfo {
            logs,
            log_entries,
            template_id,
            build_id,
            status,
            reason: None,
            image_digest: None,
        }
    }
}

/// Converts the TemplateBuildInfo value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuildInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("logs".to_string()),
            Some(
                self.logs
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            // Skipping logEntries in query parameter serialization
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("buildID".to_string()),
            Some(self.build_id.to_string()),
            // Skipping status in query parameter serialization

            // Skipping reason in query parameter serialization
            self.image_digest.as_ref().map(|image_digest| {
                ["imageDigest".to_string(), image_digest.to_string()].join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuildInfo value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuildInfo {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub logs: Vec<Vec<String>>,
            pub log_entries: Vec<Vec<models::BuildLogEntry>>,
            pub template_id: Vec<String>,
            pub build_id: Vec<String>,
            pub status: Vec<models::TemplateBuildStatus>,
            pub reason: Vec<models::BuildStatusReason>,
            pub image_digest: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuildInfo".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "logs" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in TemplateBuildInfo"
                            .to_string(),
                    ),
                    "logEntries" => return std::result::Result::Err(
                        "Parsing a container in this style is not supported in TemplateBuildInfo"
                            .to_string(),
                    ),
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "buildID" => intermediate_rep.build_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <models::TemplateBuildStatus as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "reason" => intermediate_rep.reason.push(
                        <models::BuildStatusReason as std::str::FromStr>::from_str(val)
                            .map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "imageDigest" => intermediate_rep.image_digest.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateBuildInfo".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuildInfo {
            logs: intermediate_rep
                .logs
                .into_iter()
                .next()
                .ok_or_else(|| "logs missing in TemplateBuildInfo".to_string())?,
            log_entries: intermediate_rep
                .log_entries
                .into_iter()
                .next()
                .ok_or_else(|| "logEntries missing in TemplateBuildInfo".to_string())?,
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in TemplateBuildInfo".to_string())?,
            build_id: intermediate_rep
                .build_id
                .into_iter()
                .next()
                .ok_or_else(|| "buildID missing in TemplateBuildInfo".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in TemplateBuildInfo".to_string())?,
            reason: intermediate_rep.reason.into_iter().next(),
            image_digest: intermediate_rep.image_digest.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuildInfo> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuildInfo>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuildInfo>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuildInfo - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuildInfo> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuildInfo as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuildInfo - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuildLogsResponse {
    /// Build logs structured
    #[serde(rename = "logs")]
    #[validate(nested)]
    pub logs: Vec<models::BuildLogEntry>,
}

impl TemplateBuildLogsResponse {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(logs: Vec<models::BuildLogEntry>) -> TemplateBuildLogsResponse {
        TemplateBuildLogsResponse { logs }
    }
}

/// Converts the TemplateBuildLogsResponse value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuildLogsResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping logs in query parameter serialization

        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuildLogsResponse value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuildLogsResponse {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub logs: Vec<Vec<models::BuildLogEntry>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuildLogsResponse".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "logs" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateBuildLogsResponse".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateBuildLogsResponse".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuildLogsResponse {
            logs: intermediate_rep
                .logs
                .into_iter()
                .next()
                .ok_or_else(|| "logs missing in TemplateBuildLogsResponse".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuildLogsResponse> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuildLogsResponse>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuildLogsResponse>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuildLogsResponse - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuildLogsResponse> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuildLogsResponse as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuildLogsResponse - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuildRequestV3 {
    /// Name of the template. Can include a tag with colon separator (e.g. \"my-template\" or \"my-template:v1\"). If tag is included, it will be treated as if the tag was provided in the tags array.
    #[serde(rename = "name")]
    #[validate(length(max = 128), custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Tags to assign to the template build
    #[serde(rename = "tags")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,

    /// CPU cores for the sandbox
    #[serde(rename = "cpuCount")]
    #[validate(range(min = 1u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_count: Option<u32>,

    /// Memory for the sandbox in MiB
    #[serde(rename = "memoryMB")]
    #[validate(range(min = 128u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,

    /// AgentENV extension. Build a reusable image instead of a template. The required name and the tags name the image, referenced as aenv/name:tag; an omitted tag means latest. cpuCount and memoryMB do not apply. Start the build with the Dockerfile builder; completion publishes the image and points its tags at it, and no template is created.
    #[serde(rename = "imageOnly")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_only: Option<bool>,
}

impl TemplateBuildRequestV3 {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> TemplateBuildRequestV3 {
        TemplateBuildRequestV3 {
            name: None,
            tags: None,
            cpu_count: None,
            memory_mb: None,
            image_only: Some(false),
        }
    }
}

/// Converts the TemplateBuildRequestV3 value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuildRequestV3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.name
                .as_ref()
                .map(|name| ["name".to_string(), name.to_string()].join(",")),
            self.tags.as_ref().map(|tags| {
                [
                    "tags".to_string(),
                    tags.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.cpu_count
                .as_ref()
                .map(|cpu_count| ["cpuCount".to_string(), cpu_count.to_string()].join(",")),
            self.memory_mb
                .as_ref()
                .map(|memory_mb| ["memoryMB".to_string(), memory_mb.to_string()].join(",")),
            self.image_only
                .as_ref()
                .map(|image_only| ["imageOnly".to_string(), image_only.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuildRequestV3 value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuildRequestV3 {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub name: Vec<String>,
            pub tags: Vec<Vec<String>>,
            pub cpu_count: Vec<u32>,
            pub memory_mb: Vec<u32>,
            pub image_only: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuildRequestV3".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "name" => intermediate_rep.name.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "tags" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateBuildRequestV3".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "cpuCount" => intermediate_rep.cpu_count.push(<u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "memoryMB" => intermediate_rep.memory_mb.push(<u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "imageOnly" => intermediate_rep.image_only.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateBuildRequestV3".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuildRequestV3 {
            name: intermediate_rep.name.into_iter().next(),
            tags: intermediate_rep.tags.into_iter().next(),
            cpu_count: intermediate_rep.cpu_count.into_iter().next(),
            memory_mb: intermediate_rep.memory_mb.into_iter().next(),
            image_only: intermediate_rep.image_only.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuildRequestV3> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuildRequestV3>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuildRequestV3>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuildRequestV3 - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuildRequestV3> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuildRequestV3 as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuildRequestV3 - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// How a template build was produced, recorded when the build starts. Null for templates built before build sources were recorded.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuildSourceInfo {
    /// `image` for a build from an OCI image, `template` for a build on top of another template, `dockerfile` for a build from a Dockerfile through BuildKit.
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "kind")]
    #[validate(custom(function = "check_xss_string"))]
    pub kind: String,

    /// Registry-qualified image reference the build resolved to. Present for `image` builds.
    #[serde(rename = "imageRef")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_ref: Option<String>,

    /// `sha256:` manifest digest of the image the build used. Present for `dockerfile` builds, and for `image` builds when the digest was known.
    #[serde(rename = "imageDigest")]
    #[validate(
            regex(path = *RE_TEMPLATEBUILDSOURCEINFO_IMAGE_DIGEST),
          custom(function = "check_xss_string"),
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,

    /// Snapshot ID of the template this build was made on. Present for `template` builds.
    #[serde(rename = "baseTemplateID")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_template_id: Option<String>,

    /// `sha256:` digest of the Dockerfile content, as reported by the client. Present for `dockerfile` builds when the client sent it.
    #[serde(rename = "dockerfileDigest")]
    #[validate(
            regex(path = *RE_TEMPLATEBUILDSOURCEINFO_DOCKERFILE_DIGEST),
          custom(function = "check_xss_string"),
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dockerfile_digest: Option<String>,
}

lazy_static::lazy_static! {
    static ref RE_TEMPLATEBUILDSOURCEINFO_IMAGE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}
lazy_static::lazy_static! {
    static ref RE_TEMPLATEBUILDSOURCEINFO_DOCKERFILE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}

impl TemplateBuildSourceInfo {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(kind: String) -> TemplateBuildSourceInfo {
        TemplateBuildSourceInfo {
            kind,
            image_ref: None,
            image_digest: None,
            base_template_id: None,
            dockerfile_digest: None,
        }
    }
}

/// Converts the TemplateBuildSourceInfo value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuildSourceInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("kind".to_string()),
            Some(self.kind.to_string()),
            self.image_ref
                .as_ref()
                .map(|image_ref| ["imageRef".to_string(), image_ref.to_string()].join(",")),
            self.image_digest.as_ref().map(|image_digest| {
                ["imageDigest".to_string(), image_digest.to_string()].join(",")
            }),
            self.base_template_id.as_ref().map(|base_template_id| {
                ["baseTemplateID".to_string(), base_template_id.to_string()].join(",")
            }),
            self.dockerfile_digest.as_ref().map(|dockerfile_digest| {
                [
                    "dockerfileDigest".to_string(),
                    dockerfile_digest.to_string(),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuildSourceInfo value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuildSourceInfo {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub kind: Vec<String>,
            pub image_ref: Vec<String>,
            pub image_digest: Vec<String>,
            pub base_template_id: Vec<String>,
            pub dockerfile_digest: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuildSourceInfo".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "kind" => intermediate_rep.kind.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "imageRef" => intermediate_rep.image_ref.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "imageDigest" => intermediate_rep.image_digest.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "baseTemplateID" => intermediate_rep.base_template_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "dockerfileDigest" => intermediate_rep.dockerfile_digest.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateBuildSourceInfo".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuildSourceInfo {
            kind: intermediate_rep
                .kind
                .into_iter()
                .next()
                .ok_or_else(|| "kind missing in TemplateBuildSourceInfo".to_string())?,
            image_ref: intermediate_rep.image_ref.into_iter().next(),
            image_digest: intermediate_rep.image_digest.into_iter().next(),
            base_template_id: intermediate_rep.base_template_id.into_iter().next(),
            dockerfile_digest: intermediate_rep.dockerfile_digest.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuildSourceInfo> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuildSourceInfo>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuildSourceInfo>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuildSourceInfo - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuildSourceInfo> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuildSourceInfo as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuildSourceInfo - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuildStartV2 {
    /// Image to use as a base for the template build
    #[serde(rename = "fromImage")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_image: Option<String>,

    /// Template to use as a base for the template build
    #[serde(rename = "fromTemplate")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_template: Option<String>,

    #[serde(rename = "fromImageRegistry")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_image_registry: Option<models::FromImageRegistry>,

    /// Whether the whole build should be forced to run regardless of the cache
    #[serde(rename = "force")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,

    /// List of steps to execute in the template build
    #[serde(rename = "steps")]
    #[validate(nested)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<models::TemplateStep>>,

    /// Start command to execute in the template after the build
    #[serde(rename = "startCmd")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_cmd: Option<String>,

    /// Ready check command to execute in the template after the build
    #[serde(rename = "readyCmd")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_cmd: Option<String>,
}

impl TemplateBuildStartV2 {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> TemplateBuildStartV2 {
        TemplateBuildStartV2 {
            from_image: None,
            from_template: None,
            from_image_registry: None,
            force: Some(false),
            steps: None,
            start_cmd: None,
            ready_cmd: None,
        }
    }
}

/// Converts the TemplateBuildStartV2 value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuildStartV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.from_image
                .as_ref()
                .map(|from_image| ["fromImage".to_string(), from_image.to_string()].join(",")),
            self.from_template.as_ref().map(|from_template| {
                ["fromTemplate".to_string(), from_template.to_string()].join(",")
            }),
            // Skipping fromImageRegistry in query parameter serialization
            self.force
                .as_ref()
                .map(|force| ["force".to_string(), force.to_string()].join(",")),
            // Skipping steps in query parameter serialization
            self.start_cmd
                .as_ref()
                .map(|start_cmd| ["startCmd".to_string(), start_cmd.to_string()].join(",")),
            self.ready_cmd
                .as_ref()
                .map(|ready_cmd| ["readyCmd".to_string(), ready_cmd.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuildStartV2 value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuildStartV2 {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub from_image: Vec<String>,
            pub from_template: Vec<String>,
            pub from_image_registry: Vec<models::FromImageRegistry>,
            pub force: Vec<bool>,
            pub steps: Vec<Vec<models::TemplateStep>>,
            pub start_cmd: Vec<String>,
            pub ready_cmd: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuildStartV2".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "fromImage" => intermediate_rep.from_image.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "fromTemplate" => intermediate_rep.from_template.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "fromImageRegistry" => intermediate_rep.from_image_registry.push(<models::FromImageRegistry as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "force" => intermediate_rep.force.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "steps" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateBuildStartV2".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "startCmd" => intermediate_rep.start_cmd.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "readyCmd" => intermediate_rep.ready_cmd.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateBuildStartV2".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuildStartV2 {
            from_image: intermediate_rep.from_image.into_iter().next(),
            from_template: intermediate_rep.from_template.into_iter().next(),
            from_image_registry: intermediate_rep.from_image_registry.into_iter().next(),
            force: intermediate_rep.force.into_iter().next(),
            steps: intermediate_rep.steps.into_iter().next(),
            start_cmd: intermediate_rep.start_cmd.into_iter().next(),
            ready_cmd: intermediate_rep.ready_cmd.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuildStartV2> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuildStartV2>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuildStartV2>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuildStartV2 - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuildStartV2> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuildStartV2 as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuildStartV2 - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Status of the template build
/// Enumeration of values.
/// Since this enum's variants do not hold data, we can easily define them as `#[repr(C)]`
/// which helps with FFI.
#[allow(non_camel_case_types, clippy::large_enum_variant)]
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "conversion", derive(frunk_enum_derive::LabelledGenericEnum))]
pub enum TemplateBuildStatus {
    #[serde(rename = "building")]
    Building,
    #[serde(rename = "waiting")]
    Waiting,
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "error")]
    Error,
}

impl validator::Validate for TemplateBuildStatus {
    fn validate(&self) -> std::result::Result<(), validator::ValidationErrors> {
        std::result::Result::Ok(())
    }
}

impl std::fmt::Display for TemplateBuildStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            TemplateBuildStatus::Building => write!(f, "building"),
            TemplateBuildStatus::Waiting => write!(f, "waiting"),
            TemplateBuildStatus::Ready => write!(f, "ready"),
            TemplateBuildStatus::Error => write!(f, "error"),
        }
    }
}

impl std::str::FromStr for TemplateBuildStatus {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "building" => std::result::Result::Ok(TemplateBuildStatus::Building),
            "waiting" => std::result::Result::Ok(TemplateBuildStatus::Waiting),
            "ready" => std::result::Result::Ok(TemplateBuildStatus::Ready),
            "error" => std::result::Result::Ok(TemplateBuildStatus::Error),
            _ => std::result::Result::Err(format!(r#"Value not valid: {s}"#)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuilder {
    /// Required BuildKit image exporter name for this build. The server observes its successful completion and automatically imports and publishes the template.
    #[serde(rename = "imageName")]
    #[validate(custom(function = "check_xss_string"))]
    pub image_name: String,
}

impl TemplateBuilder {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(image_name: String) -> TemplateBuilder {
        TemplateBuilder { image_name }
    }
}

/// Converts the TemplateBuilder value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("imageName".to_string()),
            Some(self.image_name.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuilder value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuilder {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub image_name: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuilder".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "imageName" => intermediate_rep.image_name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateBuilder".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuilder {
            image_name: intermediate_rep
                .image_name
                .into_iter()
                .next()
                .ok_or_else(|| "imageName missing in TemplateBuilder".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuilder> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuilder>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuilder>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuilder - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuilder> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuilder as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuilder - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateBuilderRequest {
    /// Override the final image ENTRYPOINT/CMD for template startup. Omit to use the image command; an empty string disables startup.
    #[serde(rename = "startCmd")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_cmd: Option<String>,

    /// Override the final image HEALTHCHECK before snapshot capture.
    #[serde(rename = "readyCmd")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_cmd: Option<String>,

    /// Builder preparation and Dockerfile build deadline in seconds; defaults to 3600.
    #[serde(rename = "timeout")]
    #[validate(range(min = 1u32, max = 86400u32))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,

    /// `sha256:` digest of the Dockerfile content, recorded with the template build source. Build arguments are not recorded.
    #[serde(rename = "dockerfileDigest")]
    #[validate(
            regex(path = *RE_TEMPLATEBUILDERREQUEST_DOCKERFILE_DIGEST),
          custom(function = "check_xss_string"),
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dockerfile_digest: Option<String>,
}

lazy_static::lazy_static! {
    static ref RE_TEMPLATEBUILDERREQUEST_DOCKERFILE_DIGEST: regex::Regex = regex::Regex::new("^sha256:[0-9a-f]{64}$").unwrap();
}

impl TemplateBuilderRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> TemplateBuilderRequest {
        TemplateBuilderRequest {
            start_cmd: None,
            ready_cmd: None,
            timeout: None,
            dockerfile_digest: None,
        }
    }
}

/// Converts the TemplateBuilderRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateBuilderRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            self.start_cmd
                .as_ref()
                .map(|start_cmd| ["startCmd".to_string(), start_cmd.to_string()].join(",")),
            self.ready_cmd
                .as_ref()
                .map(|ready_cmd| ["readyCmd".to_string(), ready_cmd.to_string()].join(",")),
            self.timeout
                .as_ref()
                .map(|timeout| ["timeout".to_string(), timeout.to_string()].join(",")),
            self.dockerfile_digest.as_ref().map(|dockerfile_digest| {
                [
                    "dockerfileDigest".to_string(),
                    dockerfile_digest.to_string(),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateBuilderRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateBuilderRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub start_cmd: Vec<String>,
            pub ready_cmd: Vec<String>,
            pub timeout: Vec<u32>,
            pub dockerfile_digest: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateBuilderRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "startCmd" => intermediate_rep.start_cmd.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "readyCmd" => intermediate_rep.ready_cmd.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "timeout" => intermediate_rep.timeout.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "dockerfileDigest" => intermediate_rep.dockerfile_digest.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateBuilderRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateBuilderRequest {
            start_cmd: intermediate_rep.start_cmd.into_iter().next(),
            ready_cmd: intermediate_rep.ready_cmd.into_iter().next(),
            timeout: intermediate_rep.timeout.into_iter().next(),
            dockerfile_digest: intermediate_rep.dockerfile_digest.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateBuilderRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateBuilderRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateBuilderRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateBuilderRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateBuilderRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateBuilderRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateBuilderRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateRebuildRequest {
    /// Values for the build arguments the template was built with, by name. Every name the template uses must be supplied. Values are used for this rebuild only and are never stored.
    #[serde(rename = "buildArgs")]
    #[validate(custom(function = "check_xss_map_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_args: Option<std::collections::HashMap<String, String>>,
}

impl TemplateRebuildRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new() -> TemplateRebuildRequest {
        TemplateRebuildRequest { build_args: None }
    }
}

/// Converts the TemplateRebuildRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateRebuildRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            // Skipping buildArgs in query parameter serialization

        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateRebuildRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateRebuildRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub build_args: Vec<std::collections::HashMap<String, String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateRebuildRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    "buildArgs" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateRebuildRequest".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateRebuildRequest".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateRebuildRequest {
            build_args: intermediate_rep.build_args.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateRebuildRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateRebuildRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateRebuildRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateRebuildRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateRebuildRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateRebuildRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateRebuildRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateRequestResponseV3 {
    /// Identifier of the template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Identifier of the last successful build for given template
    #[serde(rename = "buildID")]
    #[validate(custom(function = "check_xss_string"))]
    pub build_id: String,

    /// Whether the template is public or only accessible by the team
    #[serde(rename = "public")]
    pub public: bool,

    /// Names of the template
    #[serde(rename = "names")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub names: Vec<String>,

    /// Tags assigned to the template build
    #[serde(rename = "tags")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub tags: Vec<String>,

    /// Aliases of the template
    #[serde(rename = "aliases")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub aliases: Vec<String>,
}

impl TemplateRequestResponseV3 {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        build_id: String,
        public: bool,
        names: Vec<String>,
        tags: Vec<String>,
        aliases: Vec<String>,
    ) -> TemplateRequestResponseV3 {
        TemplateRequestResponseV3 {
            template_id,
            build_id,
            public,
            names,
            tags,
            aliases,
        }
    }
}

/// Converts the TemplateRequestResponseV3 value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateRequestResponseV3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("buildID".to_string()),
            Some(self.build_id.to_string()),
            Some("public".to_string()),
            Some(self.public.to_string()),
            Some("names".to_string()),
            Some(
                self.names
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("tags".to_string()),
            Some(
                self.tags
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("aliases".to_string()),
            Some(
                self.aliases
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateRequestResponseV3 value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateRequestResponseV3 {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub build_id: Vec<String>,
            pub public: Vec<bool>,
            pub names: Vec<Vec<String>>,
            pub tags: Vec<Vec<String>>,
            pub aliases: Vec<Vec<String>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateRequestResponseV3".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "buildID" => intermediate_rep.build_id.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "public" => intermediate_rep.public.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "names" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateRequestResponseV3".to_string()),
                    "tags" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateRequestResponseV3".to_string()),
                    "aliases" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateRequestResponseV3".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateRequestResponseV3".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateRequestResponseV3 {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in TemplateRequestResponseV3".to_string())?,
            build_id: intermediate_rep
                .build_id
                .into_iter()
                .next()
                .ok_or_else(|| "buildID missing in TemplateRequestResponseV3".to_string())?,
            public: intermediate_rep
                .public
                .into_iter()
                .next()
                .ok_or_else(|| "public missing in TemplateRequestResponseV3".to_string())?,
            names: intermediate_rep
                .names
                .into_iter()
                .next()
                .ok_or_else(|| "names missing in TemplateRequestResponseV3".to_string())?,
            tags: intermediate_rep
                .tags
                .into_iter()
                .next()
                .ok_or_else(|| "tags missing in TemplateRequestResponseV3".to_string())?,
            aliases: intermediate_rep
                .aliases
                .into_iter()
                .next()
                .ok_or_else(|| "aliases missing in TemplateRequestResponseV3".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateRequestResponseV3> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateRequestResponseV3>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateRequestResponseV3>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateRequestResponseV3 - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateRequestResponseV3> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateRequestResponseV3 as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateRequestResponseV3 - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

/// Step in the template build process
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateStep {
    /// Type of the step
    #[serde(rename = "type")]
    #[validate(custom(function = "check_xss_string"))]
    pub r_type: String,

    /// Arguments for the step
    #[serde(rename = "args")]
    #[validate(custom(function = "check_xss_vec_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,

    /// Hash of the files used in the step
    #[serde(rename = "filesHash")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_hash: Option<String>,

    /// Whether the step should be forced to run regardless of the cache
    #[serde(rename = "force")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

impl TemplateStep {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(r_type: String) -> TemplateStep {
        TemplateStep {
            r_type,
            args: None,
            files_hash: None,
            force: Some(false),
        }
    }
}

/// Converts the TemplateStep value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("type".to_string()),
            Some(self.r_type.to_string()),
            self.args.as_ref().map(|args| {
                [
                    "args".to_string(),
                    args.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ]
                .join(",")
            }),
            self.files_hash
                .as_ref()
                .map(|files_hash| ["filesHash".to_string(), files_hash.to_string()].join(",")),
            self.force
                .as_ref()
                .map(|force| ["force".to_string(), force.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateStep value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateStep {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub r_type: Vec<String>,
            pub args: Vec<Vec<String>>,
            pub files_hash: Vec<String>,
            pub force: Vec<bool>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateStep".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "type" => intermediate_rep.r_type.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "args" => {
                        return std::result::Result::Err(
                            "Parsing a container in this style is not supported in TemplateStep"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "filesHash" => intermediate_rep.files_hash.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "force" => intermediate_rep.force.push(
                        <bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing TemplateStep".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateStep {
            r_type: intermediate_rep
                .r_type
                .into_iter()
                .next()
                .ok_or_else(|| "type missing in TemplateStep".to_string())?,
            args: intermediate_rep.args.into_iter().next(),
            files_hash: intermediate_rep.files_hash.into_iter().next(),
            force: intermediate_rep.force.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateStep> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateStep>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateStep>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateStep - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateStep> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateStep as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateStep - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct TemplateWithBuilds {
    /// Identifier of the template
    #[serde(rename = "templateID")]
    #[validate(custom(function = "check_xss_string"))]
    pub template_id: String,

    /// Whether the template is public or only accessible by the team
    #[serde(rename = "public")]
    pub public: bool,

    /// Names of the template (namespace/alias format when namespaced)
    #[serde(rename = "names")]
    #[validate(custom(function = "check_xss_vec_string"))]
    pub names: Vec<String>,

    /// Time when the template was created
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Time when the template was last updated
    #[serde(rename = "updatedAt")]
    pub updated_at: chrono::DateTime<chrono::Utc>,

    /// Time when the template was last used
    #[serde(rename = "lastSpawnedAt")]
    pub last_spawned_at: Nullable<chrono::DateTime<chrono::Utc>>,

    /// Number of times the template was used
    #[serde(rename = "spawnCount")]
    pub spawn_count: i64,

    /// List of builds for the template
    #[serde(rename = "builds")]
    #[validate(nested)]
    pub builds: Vec<models::TemplateBuild>,
}

impl TemplateWithBuilds {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        template_id: String,
        public: bool,
        names: Vec<String>,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
        last_spawned_at: Nullable<chrono::DateTime<chrono::Utc>>,
        spawn_count: i64,
        builds: Vec<models::TemplateBuild>,
    ) -> TemplateWithBuilds {
        TemplateWithBuilds {
            template_id,
            public,
            names,
            created_at,
            updated_at,
            last_spawned_at,
            spawn_count,
            builds,
        }
    }
}

/// Converts the TemplateWithBuilds value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for TemplateWithBuilds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("templateID".to_string()),
            Some(self.template_id.to_string()),
            Some("public".to_string()),
            Some(self.public.to_string()),
            Some("names".to_string()),
            Some(
                self.names
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            // Skipping createdAt in query parameter serialization

            // Skipping updatedAt in query parameter serialization

            // Skipping lastSpawnedAt in query parameter serialization
            Some("spawnCount".to_string()),
            Some(self.spawn_count.to_string()),
            // Skipping builds in query parameter serialization
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a TemplateWithBuilds value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for TemplateWithBuilds {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub template_id: Vec<String>,
            pub public: Vec<bool>,
            pub names: Vec<Vec<String>>,
            pub created_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub updated_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub last_spawned_at: Vec<chrono::DateTime<chrono::Utc>>,
            pub spawn_count: Vec<i64>,
            pub builds: Vec<Vec<models::TemplateBuild>>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing TemplateWithBuilds".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "templateID" => intermediate_rep.template_id.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "public" => intermediate_rep.public.push(<bool as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "names" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateWithBuilds".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "createdAt" => intermediate_rep.created_at.push(<chrono::DateTime::<chrono::Utc> as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "updatedAt" => intermediate_rep.updated_at.push(<chrono::DateTime::<chrono::Utc> as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "lastSpawnedAt" => return std::result::Result::Err("Parsing a nullable type in this style is not supported in TemplateWithBuilds".to_string()),
                    #[allow(clippy::redundant_clone)]
                    "spawnCount" => intermediate_rep.spawn_count.push(<i64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "builds" => return std::result::Result::Err("Parsing a container in this style is not supported in TemplateWithBuilds".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing TemplateWithBuilds".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(TemplateWithBuilds {
            template_id: intermediate_rep
                .template_id
                .into_iter()
                .next()
                .ok_or_else(|| "templateID missing in TemplateWithBuilds".to_string())?,
            public: intermediate_rep
                .public
                .into_iter()
                .next()
                .ok_or_else(|| "public missing in TemplateWithBuilds".to_string())?,
            names: intermediate_rep
                .names
                .into_iter()
                .next()
                .ok_or_else(|| "names missing in TemplateWithBuilds".to_string())?,
            created_at: intermediate_rep
                .created_at
                .into_iter()
                .next()
                .ok_or_else(|| "createdAt missing in TemplateWithBuilds".to_string())?,
            updated_at: intermediate_rep
                .updated_at
                .into_iter()
                .next()
                .ok_or_else(|| "updatedAt missing in TemplateWithBuilds".to_string())?,
            last_spawned_at: std::result::Result::Err(
                "Nullable types not supported in TemplateWithBuilds".to_string(),
            )?,
            spawn_count: intermediate_rep
                .spawn_count
                .into_iter()
                .next()
                .ok_or_else(|| "spawnCount missing in TemplateWithBuilds".to_string())?,
            builds: intermediate_rep
                .builds
                .into_iter()
                .next()
                .ok_or_else(|| "builds missing in TemplateWithBuilds".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<TemplateWithBuilds> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<TemplateWithBuilds>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<TemplateWithBuilds>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for TemplateWithBuilds - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<TemplateWithBuilds> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <TemplateWithBuilds as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into TemplateWithBuilds - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct Volume {
    /// ID of the volume
    #[serde(rename = "volumeID")]
    #[validate(custom(function = "check_xss_string"))]
    pub volume_id: String,

    /// Name of the volume
    #[serde(rename = "name")]
    #[validate(custom(function = "check_xss_string"))]
    pub name: String,

    /// Access mode (`ro` or `exclusive`).
    #[serde(rename = "mode")]
    #[validate(custom(function = "check_xss_string"))]
    pub mode: String,

    /// Effective volume size in MiB.
    #[serde(rename = "sizeMB")]
    #[validate(range(min = 1u64))]
    pub size_mb: u64,

    /// Availability state (`ready`, `uploading`, or `failed`).
    #[serde(rename = "status")]
    #[validate(custom(function = "check_xss_string"))]
    pub status: String,

    /// Whether the volume chain is durable in the shared store.
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "publishState")]
    #[validate(custom(function = "check_xss_string"))]
    pub publish_state: String,

    /// Volume from which this volume was cloned.
    #[serde(rename = "parentVolumeId")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_volume_id: Option<Nullable<String>>,

    /// Number of logical lower layers in the volume chain.
    #[serde(rename = "layerCount")]
    #[validate(range(min = 0u32))]
    pub layer_count: u32,
}

impl Volume {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        volume_id: String,
        name: String,
        mode: String,
        size_mb: u64,
        status: String,
        publish_state: String,
        layer_count: u32,
    ) -> Volume {
        Volume {
            volume_id,
            name,
            mode,
            size_mb,
            status,
            publish_state,
            parent_volume_id: None,
            layer_count,
        }
    }
}

/// Converts the Volume value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for Volume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("volumeID".to_string()),
            Some(self.volume_id.to_string()),
            Some("name".to_string()),
            Some(self.name.to_string()),
            Some("mode".to_string()),
            Some(self.mode.to_string()),
            Some("sizeMB".to_string()),
            Some(self.size_mb.to_string()),
            Some("status".to_string()),
            Some(self.status.to_string()),
            Some("publishState".to_string()),
            Some(self.publish_state.to_string()),
            self.parent_volume_id.as_ref().map(|parent_volume_id| {
                [
                    "parentVolumeId".to_string(),
                    parent_volume_id
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
            Some("layerCount".to_string()),
            Some(self.layer_count.to_string()),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a Volume value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for Volume {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub volume_id: Vec<String>,
            pub name: Vec<String>,
            pub mode: Vec<String>,
            pub size_mb: Vec<u64>,
            pub status: Vec<String>,
            pub publish_state: Vec<String>,
            pub parent_volume_id: Vec<String>,
            pub layer_count: Vec<u32>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing Volume".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "volumeID" => intermediate_rep.volume_id.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "name" => intermediate_rep.name.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "mode" => intermediate_rep.mode.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "sizeMB" => intermediate_rep.size_mb.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "status" => intermediate_rep.status.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "publishState" => intermediate_rep.publish_state.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    "parentVolumeId" => {
                        return std::result::Result::Err(
                            "Parsing a nullable type in this style is not supported in Volume"
                                .to_string(),
                        );
                    }
                    #[allow(clippy::redundant_clone)]
                    "layerCount" => intermediate_rep.layer_count.push(
                        <u32 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing Volume".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(Volume {
            volume_id: intermediate_rep
                .volume_id
                .into_iter()
                .next()
                .ok_or_else(|| "volumeID missing in Volume".to_string())?,
            name: intermediate_rep
                .name
                .into_iter()
                .next()
                .ok_or_else(|| "name missing in Volume".to_string())?,
            mode: intermediate_rep
                .mode
                .into_iter()
                .next()
                .ok_or_else(|| "mode missing in Volume".to_string())?,
            size_mb: intermediate_rep
                .size_mb
                .into_iter()
                .next()
                .ok_or_else(|| "sizeMB missing in Volume".to_string())?,
            status: intermediate_rep
                .status
                .into_iter()
                .next()
                .ok_or_else(|| "status missing in Volume".to_string())?,
            publish_state: intermediate_rep
                .publish_state
                .into_iter()
                .next()
                .ok_or_else(|| "publishState missing in Volume".to_string())?,
            parent_volume_id: std::result::Result::Err(
                "Nullable types not supported in Volume".to_string(),
            )?,
            layer_count: intermediate_rep
                .layer_count
                .into_iter()
                .next()
                .ok_or_else(|| "layerCount missing in Volume".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<Volume> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<Volume>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<Volume>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for Volume - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<Volume> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <Volume as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into Volume - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumeCompactRequest {
    /// Name of the volume alias (head) whose target layer chain to compact.
    #[serde(rename = "alias")]
    #[validate(custom(function = "check_xss_string"))]
    pub alias: String,
}

impl VolumeCompactRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(alias: String) -> VolumeCompactRequest {
        VolumeCompactRequest { alias }
    }
}

/// Converts the VolumeCompactRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for VolumeCompactRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> =
            vec![Some("alias".to_string()), Some(self.alias.to_string())];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a VolumeCompactRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for VolumeCompactRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub alias: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing VolumeCompactRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing VolumeCompactRequest".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(VolumeCompactRequest {
            alias: intermediate_rep
                .alias
                .into_iter()
                .next()
                .ok_or_else(|| "alias missing in VolumeCompactRequest".to_string())?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<VolumeCompactRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<VolumeCompactRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<VolumeCompactRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for VolumeCompactRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<VolumeCompactRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <VolumeCompactRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into VolumeCompactRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumeCompaction {
    /// Outcome of the compaction attempt (`swapped`, `conflict`, or `noop`).
    #[serde(rename = "state")]
    #[validate(custom(function = "check_xss_string"))]
    pub state: String,

    /// Number of backing layers on the alias target before compaction.
    #[serde(rename = "depthBefore")]
    pub depth_before: u64,

    /// Total declared size of the target's layers before compaction.
    #[serde(rename = "bytesBefore")]
    pub bytes_before: u64,

    /// Size of the merged layer after compaction (`0` unless the state is `swapped`).
    #[serde(rename = "bytesAfter")]
    pub bytes_after: u64,

    /// Volume backing the alias after the attempt: the new volume ID on `swapped`, the winning target on `conflict`, or the unchanged target on `noop`.
    #[serde(rename = "target")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl VolumeCompaction {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(
        state: String,
        depth_before: u64,
        bytes_before: u64,
        bytes_after: u64,
    ) -> VolumeCompaction {
        VolumeCompaction {
            state,
            depth_before,
            bytes_before,
            bytes_after,
            target: None,
        }
    }
}

/// Converts the VolumeCompaction value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for VolumeCompaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("state".to_string()),
            Some(self.state.to_string()),
            Some("depthBefore".to_string()),
            Some(self.depth_before.to_string()),
            Some("bytesBefore".to_string()),
            Some(self.bytes_before.to_string()),
            Some("bytesAfter".to_string()),
            Some(self.bytes_after.to_string()),
            self.target
                .as_ref()
                .map(|target| ["target".to_string(), target.to_string()].join(",")),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a VolumeCompaction value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for VolumeCompaction {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub state: Vec<String>,
            pub depth_before: Vec<u64>,
            pub bytes_before: Vec<u64>,
            pub bytes_after: Vec<u64>,
            pub target: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing VolumeCompaction".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "depthBefore" => intermediate_rep.depth_before.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesBefore" => intermediate_rep.bytes_before.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "bytesAfter" => intermediate_rep.bytes_after.push(
                        <u64 as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    #[allow(clippy::redundant_clone)]
                    "target" => intermediate_rep.target.push(
                        <String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?,
                    ),
                    _ => {
                        return std::result::Result::Err(
                            "Unexpected key while parsing VolumeCompaction".to_string(),
                        );
                    }
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(VolumeCompaction {
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in VolumeCompaction".to_string())?,
            depth_before: intermediate_rep
                .depth_before
                .into_iter()
                .next()
                .ok_or_else(|| "depthBefore missing in VolumeCompaction".to_string())?,
            bytes_before: intermediate_rep
                .bytes_before
                .into_iter()
                .next()
                .ok_or_else(|| "bytesBefore missing in VolumeCompaction".to_string())?,
            bytes_after: intermediate_rep
                .bytes_after
                .into_iter()
                .next()
                .ok_or_else(|| "bytesAfter missing in VolumeCompaction".to_string())?,
            target: intermediate_rep.target.into_iter().next(),
        })
    }
}

// Methods for converting between header::IntoHeaderValue<VolumeCompaction> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<VolumeCompaction>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<VolumeCompaction>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for VolumeCompaction - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<VolumeCompaction> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <VolumeCompaction as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into VolumeCompaction - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumePromoteRequest {
    #[serde(rename = "alias")]
    #[validate(
            regex(path = *RE_VOLUMEPROMOTEREQUEST_ALIAS),
          custom(function = "check_xss_string"),
    )]
    pub alias: String,

    /// Current alias target, or null to require the alias absent.
    #[serde(rename = "expectedTarget")]
    pub expected_target: Nullable<String>,
}

lazy_static::lazy_static! {
    static ref RE_VOLUMEPROMOTEREQUEST_ALIAS: regex::Regex = regex::Regex::new("^[a-zA-Z0-9_-]+$").unwrap();
}

impl VolumePromoteRequest {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(alias: String, expected_target: Nullable<String>) -> VolumePromoteRequest {
        VolumePromoteRequest {
            alias,
            expected_target,
        }
    }
}

/// Converts the VolumePromoteRequest value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for VolumePromoteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("alias".to_string()),
            Some(self.alias.to_string()),
            Some("expectedTarget".to_string()),
            Some(
                self.expected_target
                    .as_ref()
                    .map_or("null".to_string(), |x| x.to_string()),
            ),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a VolumePromoteRequest value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for VolumePromoteRequest {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub alias: Vec<String>,
            pub expected_target: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing VolumePromoteRequest".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "expectedTarget" => return std::result::Result::Err("Parsing a nullable type in this style is not supported in VolumePromoteRequest".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing VolumePromoteRequest".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(VolumePromoteRequest {
            alias: intermediate_rep
                .alias
                .into_iter()
                .next()
                .ok_or_else(|| "alias missing in VolumePromoteRequest".to_string())?,
            expected_target: std::result::Result::Err(
                "Nullable types not supported in VolumePromoteRequest".to_string(),
            )?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<VolumePromoteRequest> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<VolumePromoteRequest>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<VolumePromoteRequest>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for VolumePromoteRequest - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<VolumePromoteRequest> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <VolumePromoteRequest as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into VolumePromoteRequest - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, validator::Validate)]
#[cfg_attr(feature = "conversion", derive(frunk::LabelledGeneric))]
pub struct VolumePromoteResponse {
    /// Promotion state (`promoted`, `conflict`, or `pending`).
    /// Note: inline enums are not fully supported by openapi-generator
    #[serde(rename = "state")]
    #[validate(custom(function = "check_xss_string"))]
    pub state: String,

    /// Alias the promotion targets.
    #[serde(rename = "alias")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,

    /// Volume the alias names.
    #[serde(rename = "volumeId")]
    #[validate(custom(function = "check_xss_string"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,

    /// Current alias target reported with a conflict.
    #[serde(rename = "currentTarget")]
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    #[serde(default = "default_optional_nullable")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_target: Option<Nullable<String>>,
}

impl VolumePromoteResponse {
    #[allow(clippy::new_without_default, clippy::too_many_arguments)]
    pub fn new(state: String) -> VolumePromoteResponse {
        VolumePromoteResponse {
            state,
            alias: None,
            volume_id: None,
            current_target: None,
        }
    }
}

/// Converts the VolumePromoteResponse value to the Query Parameters representation (style=form, explode=false)
/// specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde serializer
impl std::fmt::Display for VolumePromoteResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<Option<String>> = vec![
            Some("state".to_string()),
            Some(self.state.to_string()),
            self.alias
                .as_ref()
                .map(|alias| ["alias".to_string(), alias.to_string()].join(",")),
            self.volume_id
                .as_ref()
                .map(|volume_id| ["volumeId".to_string(), volume_id.to_string()].join(",")),
            self.current_target.as_ref().map(|current_target| {
                [
                    "currentTarget".to_string(),
                    current_target
                        .as_ref()
                        .map_or("null".to_string(), |x| x.to_string()),
                ]
                .join(",")
            }),
        ];

        write!(
            f,
            "{}",
            params.into_iter().flatten().collect::<Vec<_>>().join(",")
        )
    }
}

/// Converts Query Parameters representation (style=form, explode=false) to a VolumePromoteResponse value
/// as specified in https://swagger.io/docs/specification/serialization/
/// Should be implemented in a serde deserializer
impl std::str::FromStr for VolumePromoteResponse {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        /// An intermediate representation of the struct to use for parsing.
        #[derive(Default)]
        #[allow(dead_code)]
        struct IntermediateRep {
            pub state: Vec<String>,
            pub alias: Vec<String>,
            pub volume_id: Vec<String>,
            pub current_target: Vec<String>,
        }

        let mut intermediate_rep = IntermediateRep::default();

        // Parse into intermediate representation
        let mut string_iter = s.split(',');
        let mut key_result = string_iter.next();

        while key_result.is_some() {
            let val = match string_iter.next() {
                Some(x) => x,
                None => {
                    return std::result::Result::Err(
                        "Missing value while parsing VolumePromoteResponse".to_string(),
                    );
                }
            };

            if let Some(key) = key_result {
                #[allow(clippy::match_single_binding)]
                match key {
                    #[allow(clippy::redundant_clone)]
                    "state" => intermediate_rep.state.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "alias" => intermediate_rep.alias.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    #[allow(clippy::redundant_clone)]
                    "volumeId" => intermediate_rep.volume_id.push(<String as std::str::FromStr>::from_str(val).map_err(|x| x.to_string())?),
                    "currentTarget" => return std::result::Result::Err("Parsing a nullable type in this style is not supported in VolumePromoteResponse".to_string()),
                    _ => return std::result::Result::Err("Unexpected key while parsing VolumePromoteResponse".to_string())
                }
            }

            // Get the next key
            key_result = string_iter.next();
        }

        // Use the intermediate representation to return the struct
        std::result::Result::Ok(VolumePromoteResponse {
            state: intermediate_rep
                .state
                .into_iter()
                .next()
                .ok_or_else(|| "state missing in VolumePromoteResponse".to_string())?,
            alias: intermediate_rep.alias.into_iter().next(),
            volume_id: intermediate_rep.volume_id.into_iter().next(),
            current_target: std::result::Result::Err(
                "Nullable types not supported in VolumePromoteResponse".to_string(),
            )?,
        })
    }
}

// Methods for converting between header::IntoHeaderValue<VolumePromoteResponse> and HeaderValue

#[cfg(feature = "server")]
impl std::convert::TryFrom<header::IntoHeaderValue<VolumePromoteResponse>> for HeaderValue {
    type Error = String;

    fn try_from(
        hdr_value: header::IntoHeaderValue<VolumePromoteResponse>,
    ) -> std::result::Result<Self, Self::Error> {
        let hdr_value = hdr_value.to_string();
        match HeaderValue::from_str(&hdr_value) {
            std::result::Result::Ok(value) => std::result::Result::Ok(value),
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Invalid header value for VolumePromoteResponse - value: {hdr_value} is invalid {e}"#
            )),
        }
    }
}

#[cfg(feature = "server")]
impl std::convert::TryFrom<HeaderValue> for header::IntoHeaderValue<VolumePromoteResponse> {
    type Error = String;

    fn try_from(hdr_value: HeaderValue) -> std::result::Result<Self, Self::Error> {
        match hdr_value.to_str() {
            std::result::Result::Ok(value) => {
                match <VolumePromoteResponse as std::str::FromStr>::from_str(value) {
                    std::result::Result::Ok(value) => {
                        std::result::Result::Ok(header::IntoHeaderValue(value))
                    }
                    std::result::Result::Err(err) => std::result::Result::Err(format!(
                        r#"Unable to convert header value '{value}' into VolumePromoteResponse - {err}"#
                    )),
                }
            }
            std::result::Result::Err(e) => std::result::Result::Err(format!(
                r#"Unable to convert header: {hdr_value:?} to string: {e}"#
            )),
        }
    }
}
