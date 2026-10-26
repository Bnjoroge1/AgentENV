use super::{handle_status, Client};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Drive {
    #[serde(rename = "driveID")]
    pub drive_id: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: u64,
    pub encrypted: bool,
    pub filesystem: String,
    pub ephemeral: bool,
    pub state: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDrive<'a> {
    #[serde(rename = "sizeMB")]
    pub size_mb: u64,
    pub encrypted: bool,
    pub filesystem: &'a str,
    pub ephemeral: bool,
}

impl Client {
    pub fn create_drive(&self, request: &CreateDrive<'_>) -> Result<Drive> {
        Ok(handle_status(self.post("/drives").send_json(request))?.into_json()?)
    }

    pub fn list_drives(&self) -> Result<Vec<Drive>> {
        Ok(handle_status(self.get("/drives").call())?.into_json()?)
    }

    pub fn get_drive(&self, drive_id: &str) -> Result<Drive> {
        validate_drive_id(drive_id)?;
        Ok(handle_status(self.get(&format!("/drives/{drive_id}")).call())?.into_json()?)
    }

    pub fn delete_drive(&self, drive_id: &str) -> Result<()> {
        validate_drive_id(drive_id)?;
        handle_status(self.delete(&format!("/drives/{drive_id}")).call())?;
        Ok(())
    }
}

pub(crate) fn validate_drive_id(drive_id: &str) -> Result<()> {
    uuid::Uuid::parse_str(drive_id)
        .map(|_| ())
        .map_err(|_| anyhow::anyhow!("drive ID must be a UUID: {drive_id}"))
}

#[cfg(test)]
mod tests {
    use super::{validate_drive_id, CreateDrive};

    #[test]
    fn rejects_unsafe_drive_ids() {
        assert!(validate_drive_id("../../etc/passwd").is_err());
        assert!(validate_drive_id("not-a-uuid").is_err());
        assert!(validate_drive_id("00000000-0000-0000-0000-000000000000").is_ok());
    }

    #[test]
    fn create_drive_serializes_api_fields() {
        let request = CreateDrive {
            size_mb: 8192,
            encrypted: true,
            filesystem: "ext4",
            ephemeral: false,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["sizeMB"], 8192);
        assert_eq!(value["encrypted"], true);
        assert_eq!(value["filesystem"], "ext4");
        assert_eq!(value["ephemeral"], false);
        assert!(value.get("sizeMb").is_none());
    }
}
