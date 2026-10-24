use async_trait::async_trait;
use axum::extract::*;
use axum_extra::extract::CookieJar;
use bytes::Bytes;
use headers::Host;
use http::Method;
use serde::{Deserialize, Serialize};

use crate::{models, types::*};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DrivesDriveIdDeleteResponse {
    /// Successfully deleted the managed drive
    Status204_SuccessfullyDeletedTheManagedDrive,
    /// Bad request
    Status400_BadRequest(models::Error),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Not found
    Status404_NotFound(models::Error),
    /// Conflict
    Status409_Conflict(models::Error),
    /// Managed drives are not available on this node
    Status503_ManagedDrivesAreNotAvailableOnThisNode(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DrivesDriveIdGetResponse {
    /// Successfully retrieved the managed drive
    Status200_SuccessfullyRetrievedTheManagedDrive(models::Drive),
    /// Bad request
    Status400_BadRequest(models::Error),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Not found
    Status404_NotFound(models::Error),
    /// Managed drives are not available on this node
    Status503_ManagedDrivesAreNotAvailableOnThisNode(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DrivesGetResponse {
    /// Successfully listed managed drives
    Status200_SuccessfullyListedManagedDrives(Vec<models::Drive>),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Managed drives are not available on this node
    Status503_ManagedDrivesAreNotAvailableOnThisNode(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DrivesPostResponse {
    /// The drive was created successfully
    Status201_TheDriveWasCreatedSuccessfully(models::Drive),
    /// Bad request
    Status400_BadRequest(models::Error),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Conflict
    Status409_Conflict(models::Error),
    /// Managed drives are not available on this node
    Status503_ManagedDrivesAreNotAvailableOnThisNode(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

/// Drives
#[async_trait]
#[allow(clippy::ptr_arg)]
pub trait Drives<E: std::fmt::Debug + Send + Sync + 'static = ()>: super::ErrorHandler<E> {
    type Claims;

    /// Delete a managed drive.
    ///
    /// DrivesDriveIdDelete - DELETE /drives/{driveID}
    async fn drives_drive_id_delete(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
        path_params: &models::DrivesDriveIdDeletePathParams,
    ) -> Result<DrivesDriveIdDeleteResponse, E>;

    /// Get a managed drive.
    ///
    /// DrivesDriveIdGet - GET /drives/{driveID}
    async fn drives_drive_id_get(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
        path_params: &models::DrivesDriveIdGetPathParams,
    ) -> Result<DrivesDriveIdGetResponse, E>;

    /// List managed drives.
    ///
    /// DrivesGet - GET /drives
    async fn drives_get(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
    ) -> Result<DrivesGetResponse, E>;

    /// Create a managed drive.
    ///
    /// DrivesPost - POST /drives
    async fn drives_post(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
        body: &models::NewDrive,
    ) -> Result<DrivesPostResponse, E>;
}
