use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use async_trait::async_trait;
use axum_extra::extract::CookieJar;
use headers::Host;
use http::Method;

use agentenv_http_server::apis::volumes::*;
use agentenv_http_server::models;
use agentenv_http_server::types::Nullable;

use crate::sandbox::{normalize_mount_path, ExtraDrive};
use crate::volume::{
    PromoteOutcome, VolumeCompaction, VolumeCompactionState, VolumeError, VolumeManager,
    VolumeMode, VolumePublishState, VolumeRecord, VolumeStatus, DEFAULT_VOLUME_PAGE_SIZE,
};

use super::ApiImpl;

/// Validates requested mounts and resolves every reference to a volume id
/// without reserving anything.
///
/// Used by flows that must decide whether to reserve (for example resume
/// idempotency checks) before taking ownership of the volumes.
pub(super) async fn resolve_volume_mount_references(
    manager: &VolumeManager,
    mounts: &HashMap<String, String>,
) -> Result<HashMap<String, String>, models::Error> {
    Ok(resolve_mount_targets(manager, mounts)
        .await?
        .into_iter()
        .map(|(path, volume)| (path, volume.id))
        .collect())
}

/// Validates requested mounts and returns them as (guest path, volume record)
/// pairs in deterministic path order.
async fn resolve_mount_targets(
    manager: &VolumeManager,
    mounts: &HashMap<String, String>,
) -> Result<Vec<(String, VolumeRecord)>, models::Error> {
    let limits = manager.limits();
    if mounts.len() > limits.max_mounts {
        return Err(error_response(VolumeError::TooManyMountedVolumes {
            max_count: limits.max_mounts,
        })
        .1);
    }
    let mut volume_ids = HashSet::with_capacity(mounts.len());
    let mut normalized_paths: Vec<PathBuf> = Vec::with_capacity(mounts.len());
    let mut targets = Vec::with_capacity(mounts.len());

    let mut mounts = mounts.iter().collect::<Vec<_>>();
    mounts.sort_unstable_by_key(|(mount_path, _)| *mount_path);
    for (mount_path, reference) in mounts {
        let mount_path = normalize_mount_path(PathBuf::from(mount_path))
            .map_err(|error| ApiImpl::error(400, error.to_string()))?;
        if normalized_paths
            .iter()
            .any(|existing| existing.starts_with(&mount_path) || mount_path.starts_with(existing))
        {
            return Err(ApiImpl::error(
                400,
                format!(
                    "volume mount path overlaps another mount: {}",
                    mount_path.display()
                ),
            ));
        }
        let volume = manager
            .get(reference)
            .await
            .map_err(|error| error_response(error).1)?;
        if volume.size_mb > limits.max_size_mb {
            return Err(error_response(VolumeError::SizeLimitExceeded {
                max_size_mb: limits.max_size_mb,
            })
            .1);
        }
        if !volume_ids.insert(volume.id.clone()) {
            return Err(ApiImpl::error(
                400,
                format!("volume {} is mounted more than once", volume.id),
            ));
        }
        normalized_paths.push(mount_path.clone());
        targets.push((mount_path.to_string_lossy().into_owned(), volume));
    }

    Ok(targets)
}

pub(super) async fn resolve_volume_mounts(
    manager: &VolumeManager,
    mounts: &HashMap<String, String>,
    owner: &str,
) -> Result<(Vec<ExtraDrive>, HashMap<String, String>), models::Error> {
    let mut reserved = Vec::with_capacity(mounts.len());
    let result = resolve_volume_mounts_inner(manager, mounts, owner, &mut reserved).await;
    if result.is_err() {
        if let Err(error) = manager.replace_owner_for(owner, None, &reserved).await {
            tracing::warn!(%owner, %error, "failed to clean up volume reservations after mount resolution failed");
        }
    }
    result
}

async fn resolve_volume_mounts_inner(
    manager: &VolumeManager,
    mounts: &HashMap<String, String>,
    owner: &str,
    reserved: &mut Vec<String>,
) -> Result<(Vec<ExtraDrive>, HashMap<String, String>), models::Error> {
    let targets = resolve_mount_targets(manager, mounts).await?;
    let mut drives = Vec::with_capacity(targets.len());
    let mut normalized_mounts = HashMap::with_capacity(targets.len());

    for (normalized_path, volume) in targets {
        manager
            .reserve(&volume.id, owner)
            .await
            .map_err(|error| error_response(error).1)?;
        reserved.push(volume.id.clone());

        let mut volume = manager
            .materialize_backing(&volume.id)
            .await
            .map_err(|error| error_response(error).1)?;
        if !volume
            .backing_image_config
            .as_ref()
            .is_some_and(|path| path.is_file())
        {
            // A cache sweep may have removed the backing between reservation
            // and materialization. The volume is reserved now, so rebuild it
            // once before failing the launch with a missing config.
            volume = manager
                .materialize_backing(&volume.id)
                .await
                .map_err(|error| error_response(error).1)?;
        }
        let image_config_path = volume.backing_image_config.clone().ok_or_else(|| {
            ApiImpl::error(
                409,
                format!(
                    "volume {} has no backing image; create the volume from an image or snapshot and retry",
                    volume.id
                ),
            )
        })?;
        if !image_config_path.is_file() {
            return Err(ApiImpl::error(
                409,
                format!(
                    "volume {} backing image {} is missing; retry the create",
                    volume.id,
                    image_config_path.display()
                ),
            ));
        }

        let drive = ExtraDrive::try_new_volume(
            volume.id.clone(),
            image_config_path,
            volume.mode == VolumeMode::ReadOnly,
            PathBuf::from(&normalized_path),
            volume
                .size_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| ApiImpl::error(400, "volume size is too large"))?,
            (volume.mode == VolumeMode::Exclusive).then(|| manager.data_dir(&volume.id)),
        )
        .map_err(|error| ApiImpl::error(400, error.to_string()))?;
        drives.push(drive);
        normalized_mounts.insert(normalized_path, volume.id);
    }

    Ok((drives, normalized_mounts))
}

impl From<VolumeRecord> for models::Volume {
    fn from(record: VolumeRecord) -> Self {
        let status = match record.status {
            VolumeStatus::Ready => "ready",
            VolumeStatus::Uploading => "uploading",
            VolumeStatus::Failed => "failed",
        }
        .to_string();
        let mode = match record.mode {
            VolumeMode::ReadOnly => "ro".to_owned(),
            VolumeMode::Exclusive => "exclusive".to_owned(),
        };
        let publish_state = match record.publish_state {
            VolumePublishState::Published => "published",
            VolumePublishState::Pending => "pending",
            VolumePublishState::Discarded => "discarded",
        }
        .to_string();
        models::Volume {
            volume_id: record.id,
            name: record.name,
            mode,
            size_mb: record.size_mb,
            status,
            publish_state,
            parent_volume_id: Some(match record.parent_volume_id {
                Some(parent_volume_id) => Nullable::Present(parent_volume_id),
                None => Nullable::Null,
            }),
            layer_count: record.backing_layers.len() as u32,
        }
    }
}

impl From<VolumeCompaction> for models::VolumeCompaction {
    fn from(compaction: VolumeCompaction) -> Self {
        let state = match compaction.state {
            VolumeCompactionState::Swapped => "swapped",
            VolumeCompactionState::Conflict => "conflict",
            VolumeCompactionState::Noop => "noop",
        }
        .to_string();
        let mut model = models::VolumeCompaction::new(
            state,
            compaction.depth_before as u64,
            compaction.bytes_before,
            compaction.bytes_after,
        );
        model.target = compaction.target;
        model
    }
}

pub(super) fn error_response(error: VolumeError) -> (i32, models::Error) {
    let code = match error {
        VolumeError::InvalidName
        | VolumeError::InvalidAlias(_)
        | VolumeError::MultipleSources
        | VolumeError::SourceNotFound(_)
        | VolumeError::InvalidSize
        | VolumeError::InvalidNextToken
        | VolumeError::InvalidPageLimit
        | VolumeError::SizeLimitExceeded { .. }
        | VolumeError::SizeMismatch { .. }
        | VolumeError::SourceSizeNotMiBAligned { .. } => 400,
        VolumeError::TooManyMountedVolumes { .. } => 400,
        VolumeError::NotFound(_) => 404,
        VolumeError::NameConflict(_)
        | VolumeError::AliasConflict { .. }
        | VolumeError::Reserved(_)
        | VolumeError::Uploading(_)
        | VolumeError::Failed(_)
        | VolumeError::PendingPublish(_) => 409,
        VolumeError::StoreUnavailable(_) | VolumeError::Storage(_) => 500,
    };
    (code, ApiImpl::error(code, error.to_string()))
}

#[async_trait]
impl Volumes<()> for ApiImpl {
    type Claims = super::Claims;

    async fn volumes_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::VolumesGetQueryParams,
    ) -> Result<VolumesGetResponse, ()> {
        match self
            .volume_manager
            .list_page(
                query_params.next_token.as_deref(),
                query_params
                    .limit
                    .map(|limit| limit as usize)
                    .unwrap_or(DEFAULT_VOLUME_PAGE_SIZE),
            )
            .await
        {
            Ok(page) => Ok(
                VolumesGetResponse::Status200_SuccessfullyListedTeamVolumes {
                    body: page.records.into_iter().map(Into::into).collect(),
                    x_next_token: page.next_token,
                },
            ),
            Err(error @ (VolumeError::InvalidNextToken | VolumeError::InvalidPageLimit)) => Ok(
                VolumesGetResponse::Status400_BadRequest(error_response(error).1),
            ),
            Err(error) => Ok(VolumesGetResponse::Status500_ServerError(ApiImpl::error(
                500,
                error.to_string(),
            ))),
        }
    }

    async fn volumes_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        body: &models::NewVolume,
    ) -> Result<VolumesPostResponse, ()> {
        let mode = match body.mode.as_deref() {
            None | Some("exclusive") => VolumeMode::Exclusive,
            Some("ro") => VolumeMode::ReadOnly,
            Some(mode) => {
                return Ok(VolumesPostResponse::Status400_BadRequest(ApiImpl::error(
                    400,
                    format!("unsupported volume mode: {mode}"),
                )))
            }
        };
        let resolved_image = match (body.from_volume.is_none(), body.image.as_deref()) {
            (true, Some(image)) => match self.image_resolver.resolve(image).await {
                Ok(resolved) => Some(resolved.overlaybd_config_path),
                Err(error) => {
                    let code = if error.is_user_error() { 400 } else { 500 };
                    return Ok(match code {
                        400 => VolumesPostResponse::Status400_BadRequest(ApiImpl::error(
                            code,
                            format!("resolve volume image: {error:#}"),
                        )),
                        _ => VolumesPostResponse::Status500_ServerError(ApiImpl::error(
                            code,
                            format!("resolve volume image: {error:#}"),
                        )),
                    });
                }
            },
            _ => None,
        };

        match self
            .volume_manager
            .create_with_options(
                body.name.clone(),
                mode,
                body.from_volume.clone(),
                resolved_image,
                body.size_mb,
                body.gc_when_unaliased.unwrap_or_default(),
            )
            .await
        {
            Ok(record) => {
                Ok(VolumesPostResponse::Status201_SuccessfullyCreatedANewTeamVolume(record.into()))
            }
            Err(error) => {
                let (code, error) = error_response(error);
                match code {
                    400 => Ok(VolumesPostResponse::Status400_BadRequest(error)),
                    409 => Ok(VolumesPostResponse::Status409_Conflict(error)),
                    _ => Ok(VolumesPostResponse::Status500_ServerError(error)),
                }
            }
        }
    }

    async fn volumes_volume_id_compact_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::VolumesVolumeIdCompactPostPathParams,
        body: &models::VolumeCompactRequest,
    ) -> Result<VolumesVolumeIdCompactPostResponse, ()> {
        // The alias is normally carried in the body; fall back to the path
        // parameter when a client posts an empty alias.
        let alias = if body.alias.is_empty() {
            path_params.volume_id.as_str()
        } else {
            body.alias.as_str()
        };
        match self.volume_manager.compact(alias).await {
            Ok(compaction) => {
                let conflict = compaction.state == VolumeCompactionState::Conflict;
                let model = compaction.into();
                if conflict {
                    Ok(
                        VolumesVolumeIdCompactPostResponse::Status412_TheAliasMovedBetweenChainResolutionAndTheCompare(
                            model,
                        ),
                    )
                } else {
                    Ok(
                        VolumesVolumeIdCompactPostResponse::Status200_SuccessfullyCompactedTheVolumeAlias(
                            model,
                        ),
                    )
                }
            }
            Err(error) => {
                let (code, error) = error_response(error);
                match code {
                    400 => Ok(VolumesVolumeIdCompactPostResponse::Status400_BadRequest(
                        error,
                    )),
                    404 => Ok(VolumesVolumeIdCompactPostResponse::Status404_NotFound(
                        error,
                    )),
                    409 => Ok(VolumesVolumeIdCompactPostResponse::Status409_Conflict(
                        error,
                    )),
                    _ => Ok(VolumesVolumeIdCompactPostResponse::Status500_ServerError(
                        error,
                    )),
                }
            }
        }
    }

    async fn volumes_volume_id_delete(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::VolumesVolumeIdDeletePathParams,
    ) -> Result<VolumesVolumeIdDeleteResponse, ()> {
        match self.volume_manager.delete(&path_params.volume_id).await {
            Ok(()) => Ok(VolumesVolumeIdDeleteResponse::Status204_SuccessfullyDeletedATeamVolume),
            Err(error) => {
                let (code, error) = error_response(error);
                match code {
                    404 => Ok(VolumesVolumeIdDeleteResponse::Status404_NotFound(error)),
                    409 => Ok(VolumesVolumeIdDeleteResponse::Status409_Conflict(error)),
                    _ => Ok(VolumesVolumeIdDeleteResponse::Status500_ServerError(error)),
                }
            }
        }
    }

    async fn volumes_volume_id_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::VolumesVolumeIdGetPathParams,
    ) -> Result<VolumesVolumeIdGetResponse, ()> {
        match self.volume_manager.get(&path_params.volume_id).await {
            Ok(record) => Ok(
                VolumesVolumeIdGetResponse::Status200_SuccessfullyRetrievedATeamVolume(
                    record.into(),
                ),
            ),
            Err(error) => {
                let (code, error) = error_response(error);
                match code {
                    404 => Ok(VolumesVolumeIdGetResponse::Status404_NotFound(error)),
                    _ => Ok(VolumesVolumeIdGetResponse::Status500_ServerError(error)),
                }
            }
        }
    }

    async fn volumes_volume_id_promote_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::VolumesVolumeIdPromotePostPathParams,
        body: &models::VolumePromoteRequest,
    ) -> Result<VolumesVolumeIdPromotePostResponse, ()> {
        let expected_target = match &body.expected_target {
            Nullable::Null => None,
            Nullable::Present(value) => Some(value.as_str()),
        };
        match self
            .volume_manager
            .promote(&path_params.volume_id, &body.alias, expected_target)
            .await
        {
            Ok(PromoteOutcome::Promoted { alias, volume_id }) => {
                let mut response = models::VolumePromoteResponse::new("promoted".to_owned());
                response.alias = Some(alias);
                response.volume_id = Some(volume_id);
                Ok(VolumesVolumeIdPromotePostResponse::Status200_AliasPromoted(
                    response,
                ))
            }
            Ok(PromoteOutcome::Pending { .. }) => {
                let response = models::VolumePromoteResponse::new("pending".to_owned());
                Ok(
                    VolumesVolumeIdPromotePostResponse::
                        Status202_PromotionRecordedForDeferredPublication(response),
                )
            }
            Ok(PromoteOutcome::Conflict {
                alias: _,
                current_target,
            }) => {
                let mut response = models::VolumePromoteResponse::new("conflict".to_owned());
                response.current_target = Some(Nullable::Present(current_target));
                Ok(VolumesVolumeIdPromotePostResponse::Status409_AliasTargetConflict(response))
            }
            Err(error) => {
                let (code, error) = error_response(error);
                match code {
                    400 => Ok(VolumesVolumeIdPromotePostResponse::Status400_BadRequest(
                        error,
                    )),
                    404 => Ok(VolumesVolumeIdPromotePostResponse::Status404_NotFound(
                        error,
                    )),
                    409 => Ok(
                        VolumesVolumeIdPromotePostResponse::Status409_AliasTargetConflict(
                            models::VolumePromoteResponse {
                                state: "conflict".to_owned(),
                                alias: None,
                                volume_id: None,
                                current_target: None,
                            },
                        ),
                    ),
                    _ => Ok(VolumesVolumeIdPromotePostResponse::Status500_ServerError(
                        error,
                    )),
                }
            }
        }
    }
}
