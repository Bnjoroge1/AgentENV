//! Firecracker-based sandbox backend implementation.
//!
//! Provides [`FirecrackerSandbox`] (the concrete VM-backed sandbox) and
//! [`FirecrackerSandboxFactory`] which wires sandbox configuration from the
//! global [`ConfigManager`][crate::cfg::ConfigManager].

pub(crate) mod config;
mod connector;
mod factory;
mod generation_ledger;
mod instance;
mod memory_controller;
mod mmds;
mod overlaybd_snapshot;
mod pool;
mod process_vm_reader;
mod resources;
mod runtime;
mod sandbox;
mod socket;
mod startup_pack;
mod usage;
mod usage_meter;

pub use config::{
    FirecrackerCommonConfig, FirecrackerRuntimePolicy, FirecrackerSandboxConfig,
    FirecrackerSnapshotConfig,
};
pub use factory::FirecrackerSandboxFactory;
pub(super) use instance::FirecrackerInstance;
pub use pool::FirecrackerPool;
pub use runtime::FirecrackerRuntimeIdentity;
pub use sandbox::{FirecrackerCaptureArtifacts, FirecrackerPausedState, FirecrackerSandbox};
pub(crate) use startup_pack::record_startup_pack;
pub(crate) use usage::usage_source;
#[cfg(test)]
pub(crate) use usage::{register_usage_source, MeterStart, SandboxUsageMeter, UsageReadSource};
