//! Opt-in virtio-vsock transport for Firecracker sandboxes.
//!
//! One vsock device per sandbox carries independent per-service connections:
//! guest-to-host services (git mirror, cache proxy, host services) terminate in
//! the host-side broker ([`VsockEndpoint`]), and host-to-guest services (envd,
//! shell) are dialed on demand. There is no application-level multiplexer: each
//! request or session is its own vsock connection.
//!
//! See `docs/src/internals/vsock.md` for the design, limits and threat model.

mod endpoint;
mod forward;
pub(crate) mod policy;
mod registry;
pub(crate) mod uds;

/// Serialises the tests that open hundreds of sockets at once. Two of them
/// running together can exhaust the process fd limit and fail spuriously with
/// `EMFILE`, which looks like a bug in the code under test.
#[cfg(test)]
pub(crate) static FD_HEAVY: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

#[cfg(test)]
pub(crate) mod fixture;

/// Descriptor-heavy tests take the write side, tests that merely dial a few
/// sockets take the read side, so a flood never starves its neighbours of
/// descriptors and the suite stays within the default `ulimit -n 1024`.
#[cfg(test)]
pub(crate) static FD_HEAVY: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

use serde::{Deserialize, Serialize};

pub use endpoint::{
    FdBudget, HostService, VsockEndpoint, VsockLimits, VsockStats, VsockStream, UDS_FILE_NAME,
};
pub use forward::{register_forward_services, ForwardService};
pub use registry::{
    envd_port_is_usable, GuestConnection, ServicePort, VsockService, VsockServices, GUEST_CID,
    SHELL_PORT,
};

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
