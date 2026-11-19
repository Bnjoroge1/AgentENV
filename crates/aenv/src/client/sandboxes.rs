use super::{handle_status, Client};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Serialize)]
pub struct SandboxVolumeMount {
    pub name: String,
    pub path: String,
}

fn volume_mounts_request(
    mounts: Option<HashMap<String, String>>,
) -> Option<Vec<SandboxVolumeMount>> {
    mounts.map(|mounts| {
        mounts
            .into_iter()
            .map(|(path, name)| SandboxVolumeMount { name, path })
            .collect()
    })
}

#[derive(Debug, PartialEq, Serialize)]
pub struct AttachedDriveSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "driveID")]
    pub drive_id: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct AttachedDrive {
    #[serde(rename = "driveID")]
    pub drive_id: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "readOnly")]
    pub read_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "mountPath")]
    pub mount_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "subPath")]
    pub sub_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "diskSizeMB")]
    pub disk_size_mb: Option<u32>,
    pub source: AttachedDriveSource,
}

#[derive(Debug, Serialize)]
pub struct NewSandboxV2<'a> {
    #[serde(rename = "templateID")]
    pub template_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "volumeMounts")]
    pub volume_mounts: Option<Vec<SandboxVolumeMount>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "attachedDrives")]
    pub attached_drives: Option<Vec<AttachedDrive>>,
}

#[derive(Debug, Serialize)]
pub struct NewColdSandbox<'a> {
    pub image: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "cpuCount")]
    pub cpu_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "memoryMB")]
    pub memory_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "diskSizeMB")]
    pub disk_size_mb: Option<u32>,
    pub secure: bool,
    #[serde(skip_serializing_if = "Option::is_none", rename = "volumeMounts")]
    pub volume_mounts: Option<Vec<SandboxVolumeMount>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "attachedDrives")]
    pub attached_drives: Option<Vec<AttachedDrive>>,
}

#[derive(Deserialize)]
pub struct Sandbox {
    #[serde(rename = "sandboxID")]
    pub sandbox_id: String,
    #[serde(default, rename = "envdAccessToken")]
    pub envd_access_token: Option<String>,
    #[serde(default, rename = "trafficAccessToken")]
    pub traffic_access_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RefreshSandbox {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct ConnectSandbox {
    pub timeout: u32,
    #[serde(skip_serializing_if = "Option::is_none", rename = "volumeMounts")]
    pub volume_mounts: Option<Vec<SandboxVolumeMount>>,
}

#[derive(Deserialize)]
pub struct SandboxDetail {
    pub state: String,
    #[serde(default, rename = "envdAccessToken")]
    pub envd_access_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ListedSandbox {
    #[serde(rename = "sandboxID")]
    pub sandbox_id: String,
    #[serde(rename = "templateID")]
    pub template_id: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default, rename = "cpuCount")]
    pub cpu_count: Option<u32>,
    #[serde(default, rename = "memoryMB")]
    pub memory_mib: Option<u32>,
    #[serde(default, rename = "diskSizeMB")]
    pub disk_size_mib: Option<u32>,
    #[serde(default, rename = "startedAt")]
    pub started_at: Option<String>,
    #[serde(default, rename = "endAt")]
    pub end_at: Option<String>,
}

/// Host-measured cumulative resource usage of one sandbox
/// (`GET /sandboxes/{sandboxID}/usage`).
///
/// Counters are monotonic within one `meterGeneration`; bill a period by
/// differencing two readings. `residentByteSeconds` / `privateByteSeconds`
/// are decimal strings because they can exceed 64 bits.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsage {
    #[serde(default)]
    pub sandbox_id: String,
    #[serde(default)]
    pub meter_version: u32,
    #[serde(default)]
    pub meter_generation: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub sampled_at: String,
    #[serde(default)]
    pub terminated_at: Option<String>,
    #[serde(default)]
    pub running_ms: u64,
    #[serde(default)]
    pub vcpu_count: u32,
    #[serde(default)]
    pub configured_memory_mib: u32,
    #[serde(default)]
    pub cpu: UsageCpu,
    #[serde(default)]
    pub memory: UsageMemory,
    #[serde(default)]
    pub sampling: UsageSampling,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCpu {
    #[serde(default)]
    pub usage_usec: u64,
    #[serde(default)]
    pub user_usec: u64,
    #[serde(default)]
    pub system_usec: u64,
    #[serde(default)]
    pub guest_usec: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMemory {
    #[serde(default)]
    pub resident_bytes: u64,
    #[serde(default)]
    pub anon_bytes: u64,
    #[serde(default)]
    pub file_bytes: u64,
    #[serde(default)]
    pub shmem_bytes: u64,
    #[serde(default)]
    pub swap_bytes: u64,
    #[serde(default)]
    pub private_bytes: u64,
    #[serde(default)]
    pub peak_resident_bytes: u64,
    #[serde(default)]
    pub high_water_bytes: u64,
    #[serde(default)]
    pub resident_byte_seconds: String,
    #[serde(default)]
    pub private_byte_seconds: String,
    #[serde(default)]
    pub balloon: Option<UsageBalloon>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBalloon {
    #[serde(default)]
    pub policy: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub target_mib: u32,
    #[serde(default)]
    pub observed_target_mib: u32,
    #[serde(default)]
    pub actual_mib: Option<u32>,
    #[serde(default)]
    pub stats_available: bool,
    #[serde(default)]
    pub stats_age_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSampling {
    #[serde(default)]
    pub interval_ms: u32,
    #[serde(default)]
    pub samples: u64,
    #[serde(default)]
    pub failed_samples: u64,
    #[serde(default)]
    pub late_samples: u64,
    #[serde(default)]
    pub max_gap_ms: u64,
    #[serde(default)]
    pub degraded: bool,
}

impl Client {
    /// Fetch the host-measured cumulative usage of one sandbox.
    pub fn get_sandbox_usage(&self, sandbox_id: &str) -> Result<SandboxUsage> {
        let response = handle_status(self.get(&format!("/sandboxes/{sandbox_id}/usage")).call())?;
        response
            .into_json()
            .with_context(|| format!("parse usage response for sandbox {sandbox_id}"))
    }
}

impl Client {
    pub fn create_sandbox(
        &self,
        template_id: &str,
        timeout: Option<u32>,
        volume_mounts: Option<HashMap<String, String>>,
        attached_drives: Option<Vec<AttachedDrive>>,
    ) -> Result<Sandbox> {
        let body = NewSandboxV2 {
            template_id,
            timeout,
            volume_mounts: volume_mounts_request(volume_mounts),
            attached_drives,
        };
        let resp = handle_status(self.post("/v2/sandboxes").send_json(&body))?;
        let sandbox: Sandbox = resp.into_json()?;
        Ok(sandbox)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_cold_sandbox(
        &self,
        image: &str,
        timeout: Option<u32>,
        cpu_count: Option<u32>,
        memory_mb: Option<u32>,
        disk_size_mb: Option<u32>,
        volume_mounts: Option<HashMap<String, String>>,
        attached_drives: Option<Vec<AttachedDrive>>,
    ) -> Result<Sandbox> {
        let body = NewColdSandbox {
            image,
            timeout,
            cpu_count,
            memory_mb,
            disk_size_mb,
            secure: true,
            volume_mounts: volume_mounts_request(volume_mounts),
            attached_drives,
        };
        let resp = handle_status(self.post("/sandboxes-cold").send_json(&body))?;
        let sandbox: Sandbox = resp.into_json()?;
        Ok(sandbox)
    }

    pub fn list_sandboxes(&self) -> Result<Vec<ListedSandbox>> {
        let resp = handle_status(self.get("/v2/sandboxes").call())?;
        Ok(resp.into_json()?)
    }

    pub fn delete_sandbox(&self, id: &str) -> Result<()> {
        self.delete_sandbox_with_volume_policy(id, false)
    }

    pub fn delete_sandbox_with_volume_policy(&self, id: &str, discard_volumes: bool) -> Result<()> {
        let request = self.delete(&format!("/sandboxes/{}", id));
        let request = request.query(
            "volumes",
            if discard_volumes { "discard" } else { "commit" },
        );
        handle_status(request.call())?;
        Ok(())
    }

    pub fn pause_sandbox(&self, id: &str) -> Result<()> {
        handle_status(self.post(&format!("/sandboxes/{}/pause", id)).call())?;
        Ok(())
    }

    pub fn sandbox_state_with_timeout(
        &self,
        id: &str,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let resp = match self
            .get(&format!("/sandboxes/{}", id))
            .timeout(timeout)
            .call()
        {
            Ok(resp) => resp,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(err) => handle_status(Err(err))?,
        };
        let detail: SandboxDetail = resp.into_json()?;
        Ok(Some(detail.state))
    }

    pub fn get_sandbox(&self, id: &str) -> Result<SandboxDetail> {
        let resp = handle_status(self.get(&format!("/sandboxes/{id}")).call())?;
        Ok(resp.into_json()?)
    }

    /// `connect` resumes a paused sandbox or extends the TTL of a running one.
    ///
    /// Volume mounts are attached when the connect resumes a paused sandbox;
    /// they are validated against the sandbox's existing mounts otherwise.
    pub fn connect_sandbox(
        &self,
        id: &str,
        timeout: u32,
        volume_mounts: Option<HashMap<String, String>>,
    ) -> Result<Sandbox> {
        let body = ConnectSandbox {
            timeout,
            volume_mounts: volume_mounts_request(volume_mounts),
        };
        let resp = handle_status(
            self.post(&format!("/sandboxes/{}/connect", id))
                .send_json(&body),
        )?;
        Ok(resp.into_json()?)
    }

    pub fn set_timeout(&self, id: &str, timeout: u32) -> Result<()> {
        handle_status(
            self.post(&format!("/sandboxes/{}/timeout", id))
                .send_json(json!({ "timeout": timeout })),
        )?;
        Ok(())
    }

    pub fn refresh_sandbox(&self, id: &str, duration: Option<u32>) -> Result<()> {
        let body = RefreshSandbox { duration };
        handle_status(
            self.post(&format!("/sandboxes/{}/refreshes", id))
                .send_json(&body),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        volume_mounts_request, AttachedDrive, AttachedDriveSource, ConnectSandbox, NewColdSandbox,
        NewSandboxV2, RefreshSandbox,
    };
    use std::collections::HashMap;

    #[test]
    fn new_sandbox_serializes_template_start() {
        let body = NewSandboxV2 {
            template_id: "base-template",
            timeout: Some(300),
            volume_mounts: None,
            attached_drives: None,
        };

        let value = serde_json::to_value(body).unwrap();
        assert_eq!(value["templateID"], "base-template");
        assert_eq!(value["timeout"], 300);
        assert!(value.get("secure").is_none());
        assert!(value.get("cpuCount").is_none());
        assert!(value.get("memoryMB").is_none());
        assert!(value.get("attachedDrives").is_none());
    }

    #[test]
    fn new_sandbox_serializes_attached_drives() {
        let body = NewSandboxV2 {
            template_id: "base-template",
            timeout: None,
            volume_mounts: None,
            attached_drives: Some(vec![AttachedDrive {
                drive_id: "image_mnt_models".to_owned(),
                read_only: Some(false),
                mount_path: Some("/mnt/models".to_owned()),
                sub_path: None,
                disk_size_mb: None,
                source: AttachedDriveSource {
                    image: Some("aenv/models:v1".to_owned()),
                    drive_id: None,
                },
            }]),
        };

        let value = serde_json::to_value(body).unwrap();
        let drive = &value["attachedDrives"][0];
        assert_eq!(drive["driveID"], "image_mnt_models");
        assert_eq!(drive["readOnly"], false);
        assert_eq!(drive["mountPath"], "/mnt/models");
        assert_eq!(drive["source"]["image"], "aenv/models:v1");
    }

    #[test]
    fn new_cold_sandbox_serializes_resource_overrides() {
        let body = NewColdSandbox {
            image: "ubuntu:24.04",
            timeout: Some(300),
            cpu_count: Some(2),
            memory_mb: Some(1024),
            disk_size_mb: Some(8192),
            secure: true,
            volume_mounts: None,
            attached_drives: None,
        };

        let value = serde_json::to_value(body).unwrap();
        assert_eq!(value["image"], "ubuntu:24.04");
        assert_eq!(value["timeout"], 300);
        assert_eq!(value["cpuCount"], 2);
        assert_eq!(value["memoryMB"], 1024);
        assert_eq!(value["diskSizeMB"], 8192);
        assert_eq!(value["secure"], true);
        assert!(value.get("templateID").is_none());
    }

    #[test]
    fn managed_attachment_serializes_drive_id_source() {
        let drive = AttachedDrive {
            drive_id: "6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60".to_owned(),
            read_only: Some(true),
            mount_path: Some("/mnt/data".to_owned()),
            sub_path: Some("job".to_owned()),
            disk_size_mb: None,
            source: AttachedDriveSource {
                image: None,
                drive_id: Some("6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60".to_owned()),
            },
        };
        let value = serde_json::to_value(drive).unwrap();
        assert_eq!(value["driveID"], "6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60");
        assert_eq!(value["readOnly"], true);
        assert_eq!(value["mountPath"], "/mnt/data");
        assert_eq!(value["subPath"], "job");
        assert_eq!(value["source"]["driveID"], value["driveID"]);
        assert!(value["source"].get("image").is_none());
        assert!(value.get("hostPath").is_none());
        assert!(value.get("cacheType").is_none());
        assert!(value.get("diskSizeMB").is_none());
    }

    #[test]
    fn new_sandbox_serializes_mixed_drive_sources() {
        let body = NewSandboxV2 {
            template_id: "base-template",
            timeout: None,
            volume_mounts: None,
            attached_drives: Some(vec![
                AttachedDrive {
                    drive_id: "image_workspace".into(),
                    read_only: Some(false),
                    mount_path: Some("/workspace".into()),
                    sub_path: None,
                    disk_size_mb: None,
                    source: AttachedDriveSource {
                        image: Some("aenv/repo:main".into()),
                        drive_id: None,
                    },
                },
                AttachedDrive {
                    drive_id: "00000000-0000-4000-8000-000000000001".into(),
                    read_only: Some(false),
                    mount_path: None,
                    sub_path: None,
                    disk_size_mb: None,
                    source: AttachedDriveSource {
                        image: None,
                        drive_id: Some("00000000-0000-4000-8000-000000000001".into()),
                    },
                },
            ]),
        };
        let value = serde_json::to_value(body).unwrap();
        assert_eq!(
            value["attachedDrives"][0]["source"]["image"],
            "aenv/repo:main"
        );
        assert_eq!(
            value["attachedDrives"][1]["source"]["driveID"],
            "00000000-0000-4000-8000-000000000001"
        );
    }

    #[test]
    fn connect_sandbox_body_serializes_optional_volume_mounts() {
        let with_mounts = ConnectSandbox {
            timeout: 300,
            volume_mounts: volume_mounts_request(Some(HashMap::from([(
                "/cache".to_string(),
                "repo-cache".to_string(),
            )]))),
        };
        let value = serde_json::to_value(with_mounts).unwrap();
        assert_eq!(value["timeout"], 300);
        assert_eq!(value["volumeMounts"][0]["path"], "/cache");
        assert_eq!(value["volumeMounts"][0]["name"], "repo-cache");

        let without_mounts = ConnectSandbox {
            timeout: 300,
            volume_mounts: None,
        };
        let value = serde_json::to_value(without_mounts).unwrap();
        assert_eq!(value["timeout"], 300);
        assert!(value.get("volumeMounts").is_none());
    }

    #[test]
    fn refresh_sandbox_body_serializes_optional_duration() {
        let value = serde_json::to_value(RefreshSandbox {
            duration: Some(300),
        })
        .unwrap();

        assert_eq!(value["duration"], 300);

        let empty = serde_json::to_value(RefreshSandbox { duration: None }).unwrap();
        assert!(empty.get("duration").is_none());
    }
}
