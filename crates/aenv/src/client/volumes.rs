use super::{handle_status, Client};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    #[serde(rename = "volumeID")]
    pub volume_id: String,
    pub name: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(rename = "sizeMB")]
    pub size_mb: u64,
    pub status: String,
    #[serde(default)]
    pub publish_state: Option<String>,
    #[serde(default)]
    pub parent_volume_id: Option<String>,
    #[serde(default)]
    pub layer_count: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteVolume<'a> {
    pub alias: &'a str,
    pub expected_target: Option<&'a str>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteVolumeResponse {
    pub state: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub volume_id: Option<String>,
    #[serde(default)]
    pub current_target: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVolume<'a> {
    pub name: &'a str,
    /// Omitted for image-backed volumes without an explicit size, so the
    /// server records the image's own virtual size.
    #[serde(rename = "sizeMB", skip_serializing_if = "Option::is_none")]
    pub size_mb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_volume: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gc_when_unaliased: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactVolumeResult {
    pub state: String,
    pub depth_before: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Serialize)]
struct CompactVolume<'a> {
    alias: &'a str,
}

impl Client {
    pub fn create_volume(&self, request: &CreateVolume<'_>) -> Result<Volume> {
        Ok(handle_status(self.post("/volumes").send_json(request))?.into_json()?)
    }

    /// Compacts the chain behind `alias`. A lost compare-and-swap answers
    /// HTTP 412 with the same report shape as a successful attempt, so that
    /// status is parsed rather than treated as a transport failure.
    pub fn compact_volume(&self, alias: &str) -> Result<CompactVolumeResult> {
        validate_volume_reference(alias)?;
        let path = format!("/volumes/{alias}/compact");
        match self.post(&path).send_json(&CompactVolume { alias }) {
            Ok(response) => Ok(response.into_json()?),
            Err(ureq::Error::Status(412, response)) => Ok(response.into_json()?),
            Err(error) => Err(handle_status(Err(error)).unwrap_err()),
        }
    }

    pub fn list_volumes(&self) -> Result<Vec<Volume>> {
        let mut volumes = Vec::new();
        let mut next_token: Option<String> = None;
        loop {
            let mut request = self.get("/volumes").query("limit", "100");
            if let Some(token) = next_token.as_deref() {
                request = request.query("nextToken", token);
            }
            let response = handle_status(request.call())?;
            next_token = response
                .header("x-next-token")
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string);
            volumes.append(&mut response.into_json()?);
            if next_token.is_none() {
                return Ok(volumes);
            }
        }
    }

    pub fn get_volume(&self, volume: &str) -> Result<Volume> {
        validate_volume_reference(volume)?;
        Ok(handle_status(self.get(&format!("/volumes/{volume}")).call())?.into_json()?)
    }

    pub fn delete_volume(&self, volume: &str) -> Result<()> {
        validate_volume_reference(volume)?;
        handle_status(self.delete(&format!("/volumes/{volume}")).call())?;
        Ok(())
    }

    pub fn promote_volume(
        &self,
        volume: &str,
        request: &PromoteVolume<'_>,
    ) -> Result<PromoteVolumeResponse> {
        validate_volume_reference(volume)?;
        validate_volume_reference(request.alias)?;
        Ok(handle_status(
            self.post(&format!("/volumes/{volume}/promote"))
                .send_json(request),
        )?
        .into_json()?)
    }
}

pub(crate) fn validate_volume_reference(volume: &str) -> Result<()> {
    if !volume.is_empty()
        && volume
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        Ok(())
    } else {
        anyhow::bail!(
            "volume reference must contain only letters, numbers, underscores, or hyphens"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_volume_reference, CompactVolumeResult, CreateVolume};

    #[test]
    fn rejects_unsafe_volume_references() {
        assert!(validate_volume_reference("../volume").is_err());
        assert!(validate_volume_reference("volume/name").is_err());
        assert!(validate_volume_reference("volume_name-1").is_ok());
    }

    #[test]
    fn compact_volume_result_parses_camel_case_response() {
        let result: CompactVolumeResult = serde_json::from_value(serde_json::json!({
            "state": "swapped",
            "depthBefore": 3,
            "bytesBefore": 4096,
            "bytesAfter": 1024,
            "target": "vol_1"
        }))
        .unwrap();
        assert_eq!(result.state, "swapped");
        assert_eq!(result.depth_before, 3);
        assert_eq!(result.bytes_before, 4096);
        assert_eq!(result.bytes_after, 1024);
        assert_eq!(result.target.as_deref(), Some("vol_1"));

        let noop: CompactVolumeResult = serde_json::from_value(serde_json::json!({
            "state": "noop",
            "depthBefore": 1,
            "bytesBefore": 4096,
            "bytesAfter": 0
        }))
        .unwrap();
        assert_eq!(noop.target, None);
    }

    #[test]
    fn create_volume_serializes_issue_fields() {
        let request = CreateVolume {
            name: "my-data",
            size_mb: Some(2048),
            mode: Some("exclusive"),
            from_volume: Some("parent"),
            image: None,
            gc_when_unaliased: Some(true),
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "name": "my-data",
                "sizeMB": 2048,
                "mode": "exclusive",
                "fromVolume": "parent",
                "gcWhenUnaliased": true
            })
        );

        // An image-backed volume omits the size entirely so the server records
        // the image's own virtual size.
        let request = CreateVolume {
            name: "models",
            size_mb: None,
            mode: Some("ro"),
            from_volume: None,
            image: Some("ghcr.io/example/models:latest"),
            gc_when_unaliased: None,
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "name": "models",
                "mode": "ro",
                "image": "ghcr.io/example/models:latest"
            })
        );
    }
}
