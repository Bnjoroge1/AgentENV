use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotRuntimeVersions {
    pub kernel_version: String,
    pub firecracker_version: String,
    pub envd_version: String,
    #[serde(default)]
    pub tools_drive_version: String,
    /// Installed-kernel key (`<deps>/kernel/<key>/vmlinux.bin`) of the guest
    /// kernel, when it came from the managed deps tree. Absent on legacy records
    /// and for kernels configured with an explicit `[kernel] image_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_deps_version: Option<String>,
    /// `sha256:<hex>` digest of the guest kernel image file. Absent on legacy
    /// records. Kernel identity is metadata only: restore never consults it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_image_digest: Option<String>,
}

impl SnapshotRuntimeVersions {
    pub fn new(
        kernel_version: String,
        firecracker_version: String,
        envd_version: String,
        tools_drive_version: String,
    ) -> Self {
        Self {
            kernel_version,
            firecracker_version,
            envd_version,
            tools_drive_version,
            kernel_deps_version: None,
            kernel_image_digest: None,
        }
    }

    /// Records which kernel image the sandbox or template runs on.
    pub fn with_kernel_identity(
        mut self,
        kernel_deps_version: Option<String>,
        kernel_image_digest: Option<String>,
    ) -> Self {
        self.kernel_deps_version = kernel_deps_version;
        self.kernel_image_digest = kernel_image_digest;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_runtime_versions_load_without_kernel_identity() {
        let legacy = serde_json::json!({
            "kernel_version": "6.1.175",
            "firecracker_version": "1.16.1",
            "envd_version": "0.2.0",
            "tools_drive_version": "0.1.0",
        });

        let versions: SnapshotRuntimeVersions = serde_json::from_value(legacy).unwrap();

        assert_eq!(versions.kernel_version, "6.1.175");
        assert_eq!(versions.kernel_deps_version, None);
        assert_eq!(versions.kernel_image_digest, None);
    }

    #[test]
    fn unrecorded_kernel_identity_is_not_serialized() {
        let versions = SnapshotRuntimeVersions::new(
            "6.1.175".to_string(),
            "1.16.1".to_string(),
            "0.2.0".to_string(),
            "0.1.0".to_string(),
        );

        let serialized = serde_json::to_value(&versions).unwrap();

        assert!(serialized.get("kernel_deps_version").is_none());
        assert!(serialized.get("kernel_image_digest").is_none());
    }

    #[test]
    fn recorded_kernel_identity_round_trips() {
        let versions = SnapshotRuntimeVersions::new(
            "6.18.0-preloop3".to_string(),
            "1.16.1".to_string(),
            "0.2.0".to_string(),
            "0.1.0".to_string(),
        )
        .with_kernel_identity(
            Some("6.18.0-preloop3".to_string()),
            Some(format!("sha256:{}", "a".repeat(64))),
        );

        let json = serde_json::to_string(&versions).unwrap();
        let restored: SnapshotRuntimeVersions = serde_json::from_str(&json).unwrap();

        assert_eq!(
            restored.kernel_deps_version.as_deref(),
            Some("6.18.0-preloop3")
        );
        assert_eq!(restored.kernel_image_digest, versions.kernel_image_digest);
    }
}
