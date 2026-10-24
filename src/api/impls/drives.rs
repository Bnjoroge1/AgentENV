use std::sync::Arc;

use async_trait::async_trait;
use axum_extra::extract::CookieJar;
use headers::Host;
use http::Method;

use agentenv_http_server::apis::drives::*;
use agentenv_http_server::models;

use crate::cfg::ConfigManager;
use crate::drive::{
    DriveCreateRequest, DriveError, DriveFilesystem, DriveManager, DriveRecord, DriveState,
};

use super::ApiImpl;

impl From<DriveRecord> for models::Drive {
    fn from(record: DriveRecord) -> Self {
        models::Drive {
            drive_id: record.id,
            size_mb: record.size_mb,
            encrypted: record.encrypted,
            filesystem: match record.filesystem {
                DriveFilesystem::Ext4 => models::DriveFilesystem::Ext4,
                DriveFilesystem::None => models::DriveFilesystem::None,
            },
            ephemeral: record.ephemeral,
            state: match record.state {
                DriveState::Creating => models::DriveState::Creating,
                DriveState::Ready => models::DriveState::Ready,
                DriveState::Reserved => models::DriveState::Reserved,
                DriveState::Attached => models::DriveState::Attached,
                DriveState::Deleting => models::DriveState::Deleting,
                DriveState::Failed => models::DriveState::Failed,
            },
            created_at: record.created_at,
        }
    }
}

impl From<&models::NewDrive> for DriveCreateRequest {
    fn from(body: &models::NewDrive) -> Self {
        Self {
            size_mb: body.size_mb,
            encrypted: body.encrypted.unwrap_or(true),
            filesystem: match body.filesystem {
                Some(models::DriveFilesystem::None) => DriveFilesystem::None,
                Some(models::DriveFilesystem::Ext4) | None => DriveFilesystem::Ext4,
            },
            ephemeral: body.ephemeral.unwrap_or(false),
        }
    }
}

/// Maps a typed backend error to an HTTP status and a caller-safe message.
///
/// Backend failures can embed host state paths, device-mapper names, and
/// subprocess output. Those details stay in the server log; the HTTP body
/// carries only a fixed message so drive APIs never disclose host layout.
pub(super) fn error_response(err: DriveError) -> (i32, models::Error) {
    match err {
        DriveError::Invalid(message) => (400, models::Error::new(400, message)),
        DriveError::NotFound(message) => (404, models::Error::new(404, message)),
        DriveError::Conflict(message) => (409, models::Error::new(409, message)),
        DriveError::Unavailable(_) => (
            503,
            models::Error::new(
                503,
                "managed drives are not available on this node".to_owned(),
            ),
        ),
        DriveError::Backend(detail) => {
            tracing::error!(
                target: "agentenv",
                error = %detail,
                "managed drive backend operation failed"
            );
            (
                500,
                models::Error::new(500, "managed drive backend operation failed".to_owned()),
            )
        }
    }
}

/// Returns the process-wide drive manager, or an HTTP error when managed
/// drives are not available on this node. Failures are reported as 503 when
/// the operator has not enabled drives, because that is a deployment state
/// rather than a request or server fault.
fn drive_manager() -> Result<Arc<DriveManager>, models::Error> {
    match DriveManager::global() {
        Ok(manager) => Ok(manager),
        Err(err) => {
            let unavailable = matches!(&err, DriveError::Unavailable(_))
                || !ConfigManager::global_config().drive.enabled();
            tracing::error!(
                target: "agentenv",
                error = %err.detail(),
                "managed drive manager unavailable"
            );
            if unavailable {
                Err(models::Error::new(
                    503,
                    "managed drives are not available on this node".to_owned(),
                ))
            } else {
                Err(models::Error::new(
                    500,
                    "managed drive subsystem initialization failed".to_owned(),
                ))
            }
        }
    }
}

#[async_trait]
impl Drives<()> for ApiImpl {
    type Claims = super::Claims;

    async fn drives_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
    ) -> Result<DrivesGetResponse, ()> {
        let manager = match drive_manager() {
            Ok(manager) => manager,
            Err(err) if err.code == 503 => {
                return Ok(
                    DrivesGetResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(err),
                );
            }
            Err(err) => return Ok(DrivesGetResponse::Status500_ServerError(err)),
        };
        match manager.list().await {
            Ok(records) => Ok(
                DrivesGetResponse::Status200_SuccessfullyListedManagedDrives(
                    records.into_iter().map(models::Drive::from).collect(),
                ),
            ),
            Err(err) => {
                let (code, err) = error_response(err);
                Ok(match code {
                    503 => DrivesGetResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(err),
                    _ => DrivesGetResponse::Status500_ServerError(err),
                })
            }
        }
    }

    async fn drives_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        body: &models::NewDrive,
    ) -> Result<DrivesPostResponse, ()> {
        let manager = match drive_manager() {
            Ok(manager) => manager,
            Err(err) if err.code == 503 => {
                return Ok(
                    DrivesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(err),
                );
            }
            Err(err) => return Ok(DrivesPostResponse::Status500_ServerError(err)),
        };
        let request = DriveCreateRequest::from(body);
        match manager.create(request).await {
            Ok(record) => {
                Ok(DrivesPostResponse::Status201_TheDriveWasCreatedSuccessfully(record.into()))
            }
            Err(err) => {
                let (code, err) = error_response(err);
                Ok(match code {
                    400 => DrivesPostResponse::Status400_BadRequest(err),
                    409 => DrivesPostResponse::Status409_Conflict(err),
                    503 => {
                        DrivesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(err)
                    }
                    _ => DrivesPostResponse::Status500_ServerError(err),
                })
            }
        }
    }

    async fn drives_drive_id_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::DrivesDriveIdGetPathParams,
    ) -> Result<DrivesDriveIdGetResponse, ()> {
        let manager = match drive_manager() {
            Ok(manager) => manager,
            Err(err) if err.code == 503 => {
                return Ok(
                    DrivesDriveIdGetResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(err),
                );
            }
            Err(err) => return Ok(DrivesDriveIdGetResponse::Status500_ServerError(err)),
        };
        match manager.get(&path_params.drive_id).await {
            Ok(record) => Ok(
                DrivesDriveIdGetResponse::Status200_SuccessfullyRetrievedTheManagedDrive(
                    record.into(),
                ),
            ),
            Err(err) => {
                let (code, err) = error_response(err);
                Ok(match code {
                    400 => DrivesDriveIdGetResponse::Status400_BadRequest(err),
                    404 => DrivesDriveIdGetResponse::Status404_NotFound(err),
                    503 => {
                        DrivesDriveIdGetResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(
                            err,
                        )
                    }
                    _ => DrivesDriveIdGetResponse::Status500_ServerError(err),
                })
            }
        }
    }

    async fn drives_drive_id_delete(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::DrivesDriveIdDeletePathParams,
    ) -> Result<DrivesDriveIdDeleteResponse, ()> {
        let manager = match drive_manager() {
            Ok(manager) => manager,
            Err(err) if err.code == 503 => {
                return Ok(
                    DrivesDriveIdDeleteResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(
                        err,
                    ),
                );
            }
            Err(err) => return Ok(DrivesDriveIdDeleteResponse::Status500_ServerError(err)),
        };
        match manager.delete(&path_params.drive_id).await {
            Ok(()) => Ok(DrivesDriveIdDeleteResponse::Status204_SuccessfullyDeletedTheManagedDrive),
            Err(err) => {
                let (code, err) = error_response(err);
                Ok(match code {
                    400 => DrivesDriveIdDeleteResponse::Status400_BadRequest(err),
                    404 => DrivesDriveIdDeleteResponse::Status404_NotFound(err),
                    409 => DrivesDriveIdDeleteResponse::Status409_Conflict(err),
                    503 => {
                        DrivesDriveIdDeleteResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(
                            err,
                        )
                    }
                    _ => DrivesDriveIdDeleteResponse::Status500_ServerError(err),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{error_response, DriveCreateRequest};
    use crate::drive::{DriveError, DriveFilesystem};
    use agentenv_http_server::models;

    #[test]
    fn backend_errors_do_not_echo_host_details() {
        let (code, err) = error_response(DriveError::Backend(
            "dmsetup /dev/mapper/aenv-secret failed at /var/lib/aenv/drives/state.json".to_owned(),
        ));
        assert_eq!(code, 500);
        assert_eq!(err.message, "managed drive backend operation failed");
        assert!(!err.message.contains("/dev/mapper"));
        assert!(!err.message.contains("/var/lib/aenv"));
    }

    #[test]
    fn caller_errors_keep_their_status() {
        for (error, expected) in [
            (DriveError::Invalid("size too large".to_owned()), 400),
            (DriveError::NotFound("no such drive".to_owned()), 404),
            (DriveError::Conflict("drive is attached".to_owned()), 409),
            (DriveError::Unavailable("pool missing".to_owned()), 503),
        ] {
            let (code, err) = error_response(error);
            assert_eq!(code, expected);
            assert_eq!(err.code, expected);
        }
    }

    #[test]
    fn new_drive_defaults_match_api_contract() {
        let body = models::NewDrive {
            size_mb: 8192,
            encrypted: None,
            filesystem: None,
            ephemeral: None,
        };
        let request = DriveCreateRequest::from(&body);
        assert_eq!(request.size_mb, 8192);
        assert!(request.encrypted);
        assert_eq!(request.filesystem, DriveFilesystem::Ext4);
        assert!(!request.ephemeral);
    }
}
