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
    /// Whether the capture's guest had the vsock relay executable
    /// (`/agentenv/aenv-vsock-relay`). Required-mode launches refuse a snapshot
    /// whose relay availability was not proven, because a resume never probes
    /// the guest and a device without a relay cannot carry traffic. Records
    /// written before the probe existed deserialize to `false`.
    #[serde(default)]
    pub vsock_relay: bool,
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
            vsock_relay: false,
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

    /// Record whether the guest image ships the vsock relay. Set from the
    /// capture-time guest probe; never inferred from host configuration.
    pub fn with_vsock_relay(mut self, vsock_relay: bool) -> Self {
        self.vsock_relay = vsock_relay;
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
        assert!(!versions.vsock_relay);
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
        assert_eq!(
            serialized.get("vsock_relay"),
            Some(&serde_json::json!(false))
        );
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

    #[test]
    fn vsock_relay_round_trips() {
        let versions = SnapshotRuntimeVersions::new(
            "6.18.0-preloop3".to_string(),
            "1.16.1".to_string(),
            "0.5.15".to_string(),
            "0.1.0-vsock.3".to_string(),
        )
        .with_vsock_relay(true);

        let json = serde_json::to_string(&versions).unwrap();
        let restored: SnapshotRuntimeVersions = serde_json::from_str(&json).unwrap();

        assert!(restored.vsock_relay);
    }
}
