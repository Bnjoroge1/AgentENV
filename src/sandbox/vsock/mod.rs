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

#[cfg(test)]
pub(crate) mod fixture;

/// Descriptor-heavy tests take the write side, tests that merely dial a few
/// sockets take the read side, so a flood never starves its neighbours of
/// descriptors and the suite stays within the default `ulimit -n 1024`.
#[cfg(test)]
pub(crate) static FD_HEAVY: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

pub use endpoint::{FdBudget, HostService, VsockEndpoint, VsockLimits, VsockStats, VsockStream};
pub use forward::{register_forward_services, ForwardService};
pub use registry::{GuestConnection, VsockService, VsockServices};
// Defined in the leaf `vsock_spec` module so `cfg` and snapshot manifests can
// name them without depending on the sandbox runtime; this is their public path.
pub use crate::vsock_spec::{
    envd_port_is_usable, ServicePort, VsockDevice, GUEST_CID, SHELL_PORT, UDS_FILE_NAME,
};
