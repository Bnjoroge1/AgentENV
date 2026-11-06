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

    pub fn storage_gc(&self, grace_secs: u64, dry_run: bool) -> Result<StorageGcReport> {
        Ok(
            handle_status(self.post("/storage/gc").send_json(&RunStorageGc {
                grace_secs,
                dry_run,
            }))?
            .into_json()?,
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageGcReport {
    pub marked_layers: u64,
    pub unreferenced_layers: u64,
    pub deleted_layers: u64,
    pub deleted_volumes: u64,
    pub bytes_freed: u64,
    pub lease_held: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunStorageGc {
    grace_secs: u64,
    dry_run: bool,
}

#[cfg(test)]
mod tests {
    use super::{RunStorageGc, StorageGcReport};

    #[test]
    fn storage_gc_request_uses_camel_case_wire_names() {
        assert_eq!(
            serde_json::to_value(RunStorageGc {
                grace_secs: 3600,
                dry_run: true,
            })
            .unwrap(),
            serde_json::json!({ "graceSecs": 3600, "dryRun": true })
        );
    }

    #[test]
    fn storage_gc_report_parses_camel_case_response() {
        let report: StorageGcReport = serde_json::from_value(serde_json::json!({
            "markedLayers": 4,
            "unreferencedLayers": 2,
            "deletedLayers": 1,
            "deletedVolumes": 3,
            "bytesFreed": 8192,
            "leaseHeld": false
        }))
        .unwrap();
        assert_eq!(report.marked_layers, 4);
        assert_eq!(report.unreferenced_layers, 2);
        assert_eq!(report.deleted_layers, 1);
        assert_eq!(report.deleted_volumes, 3);
        assert_eq!(report.bytes_freed, 8192);
        assert!(!report.lease_held);
    }
}
