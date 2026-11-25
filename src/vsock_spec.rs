//! The fixed vsock contract that configuration, persisted state and the
//! sandbox runtime all name: the guest CID, the host socket's file name, the
//! service port allowlist and the device record stored in snapshots.
//!
//! This is a leaf module on purpose. `cfg` validates ports against it and
//! snapshot manifests persist [`VsockDevice`], while the broker that depends on
//! both lives in `sandbox::vsock`. Defining these items there made `cfg` and
//! `snapshot` depend on `sandbox`, which already depends on them; the
//! `module_cycles` test rejects that.

use serde::{Deserialize, Serialize};

/// Guest CID used by every sandbox. Isolation comes from the per-sandbox host
/// socket path, not from the CID.
pub const GUEST_CID: u32 = 3;

/// File name of Firecracker's host-side vsock socket inside the work dir.
///
/// The path is relative on purpose: Firecracker runs with the sandbox work dir
/// as its working directory, stores the literal string in snapshots and
/// re-binds it relative to the restored process's directory, so every restored
/// or forked child gets its own socket.
pub const UDS_FILE_NAME: &str = "vsock.sock";

/// Host-initiated shell/SSH relay port inside the guest (127.0.0.1:22).
pub const SHELL_PORT: u32 = 5004;

/// Port reserved for a future guest-to-host service; never bound.
const RESERVED_PORT: u32 = 5002;

/// Guest-to-host service ports. The numeric values are part of the guest relay
/// contract (baked into the tools drive).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ServicePort {
    GitMirror = 5000,
    CacheProxy = 5001,
    HostServices = 5003,
}

impl ServicePort {
    pub const ALL: [ServicePort; 3] = [
        ServicePort::GitMirror,
        ServicePort::CacheProxy,
        ServicePort::HostServices,
    ];

    /// The vsock port number the guest dials.
    pub const fn port(self) -> u32 {
        self as u32
    }

    /// Low-cardinality metric/log label.
    pub const fn name(self) -> &'static str {
        match self {
            ServicePort::GitMirror => "git",
            ServicePort::CacheProxy => "cache",
            ServicePort::HostServices => "services",
        }
    }
}

/// Whether `port` can carry envd without colliding with a fixed service port.
pub fn envd_port_is_usable(port: u16) -> bool {
    let port = u32::from(port);
    port != 0
        && port != RESERVED_PORT
        && port != SHELL_PORT
        && ServicePort::ALL
            .iter()
            .all(|service| service.port() != port)
}

/// The vsock device a sandbox was booted with.
///
/// Persisted in Firecracker common/snapshot configs and snapshot manifests.
/// Firecracker devices are fixed before boot, so a snapshot either has this
/// device or can never gain it; records written before vsock existed
/// deserialize to `None` and keep working over TCP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VsockDevice {
    pub guest_cid: u32,
    /// Relative to the Firecracker working directory.
    pub uds_path: String,
}

impl VsockDevice {
    pub fn standard() -> Self {
        Self {
            guest_cid: GUEST_CID,
            uds_path: UDS_FILE_NAME.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_ports_match_the_guest_contract() {
        assert_eq!(ServicePort::GitMirror.port(), 5000);
        assert_eq!(ServicePort::CacheProxy.port(), 5001);
        assert_eq!(ServicePort::HostServices.port(), 5003);
        assert!(ServicePort::ALL.iter().all(|p| p.port() < 1 << 30));
    }

    #[test]
    fn envd_port_cannot_shadow_fixed_ports() {
        assert!(envd_port_is_usable(49983));
        for port in [0u16, 5000, 5001, 5002, 5003, 5004] {
            assert!(!envd_port_is_usable(port), "{port}");
        }
    }

    #[test]
    fn device_record_keeps_its_persisted_shape() {
        // Snapshot manifests and common configs written by earlier builds carry
        // exactly this JSON; changing it would strand them.
        let stored = serde_json::json!({ "guestCid": 3, "udsPath": "vsock.sock" });
        assert_eq!(
            serde_json::to_value(VsockDevice::standard()).unwrap(),
            stored
        );
        assert_eq!(
            serde_json::from_value::<VsockDevice>(stored).unwrap(),
            VsockDevice::standard()
        );
    }
}
