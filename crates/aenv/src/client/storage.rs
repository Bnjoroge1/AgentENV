use super::{handle_status, Client};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageHealth {
    /// `up`, `degraded`, `down`, or `null` when the backend has no remote store.
    #[serde(default)]
    pub primary: Option<String>,
    pub fallback_configured: bool,
    /// Unix milliseconds until which the read breaker bypasses the primary.
    #[serde(default)]
    pub breaker_open_until: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub pending_publishes: u64,
}

impl Client {
    pub fn storage_health(&self) -> Result<StorageHealth> {
        Ok(handle_status(self.get("/storage/health").call())?.into_json()?)
    }
}
