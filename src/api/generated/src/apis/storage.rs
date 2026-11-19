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
pub enum StorageGcPostResponse {
    /// Successfully ran storage garbage collection
    Status200_SuccessfullyRanStorageGarbageCollection(models::StorageGcReport),
    /// Bad request
    Status400_BadRequest(models::Error),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum StorageHealthGetResponse {
    /// Successfully retrieved storage health
    Status200_SuccessfullyRetrievedStorageHealth(models::StorageHealth),
    /// Authentication error
    Status401_AuthenticationError(models::Error),
    /// Server error
    Status500_ServerError(models::Error),
}

/// Storage
#[async_trait]
#[allow(clippy::ptr_arg)]
pub trait Storage<E: std::fmt::Debug + Send + Sync + 'static = ()>: super::ErrorHandler<E> {
    type Claims;

    /// Run storage garbage collection.
    ///
    /// StorageGcPost - POST /storage/gc
    async fn storage_gc_post(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
        body: &models::StorageGcRequest,
    ) -> Result<StorageGcPostResponse, E>;

    /// Storage health.
    ///
    /// StorageHealthGet - GET /storage/health
    async fn storage_health_get(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
    ) -> Result<StorageHealthGetResponse, E>;
}
