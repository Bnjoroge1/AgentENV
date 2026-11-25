use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotRuntimeVersions {
    pub kernel_version: String,
    pub firecracker_version: String,
    pub envd_version: String,
    #[serde(default)]
    pub tools_drive_version: String,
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
            vsock_relay: false,
        }
    }

    /// Record whether the guest image ships the vsock relay. Set from the
    /// capture-time guest probe; never inferred from host configuration.
    pub fn with_vsock_relay(mut self, vsock_relay: bool) -> Self {
        self.vsock_relay = vsock_relay;
        self
    }
}
