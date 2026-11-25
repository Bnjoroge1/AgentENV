//! Snapshot admission policy for `vsock.required`.
//!
//! A snapshot is the only launch source that can silently lack the transport:
//! Firecracker devices are fixed at boot, so a snapshot captured without one
//! can never gain one, and a resume never boots a guest, which means no
//! in-guest probe can run before traffic flows. Required mode therefore checks
//! the recorded metadata before the VM is restored:
//!
//! 1. the manifest records a vsock device;
//! 2. the capture's kernel version matches the kernel this node supports; and
//! 3. the capture recorded that the guest image shipped the vsock relay.
//!
//! The check runs on create-from-template and resume because both restore a
//! snapshot through the same manifest-consuming constructor.

use anyhow::{bail, Result};

use crate::snapshot::{SandboxSnapshotManifest, SnapshotRuntimeVersions};

/// Refuse a snapshot that cannot honour `vsock.required`.
///
/// `supported_kernel_version` is the node's own kernel version (configured or
/// from the bundled deps manifest). A snapshot is accepted only when all three
/// recorded facts are present. With `required = false` this is a no-op.
///
/// Errors name the failing condition, the snapshot's recorded value and the
/// value required mode supports, so an operator can tell which side is stale.
pub(crate) fn ensure_snapshot_supported(
    required: bool,
    supported_kernel_version: &str,
    manifest: &SandboxSnapshotManifest,
    runtime_versions: &SnapshotRuntimeVersions,
) -> Result<()> {
    if !required {
        return Ok(());
    }

    if manifest.vsock.is_none() {
        bail!(
            "vsock.required rejects snapshot: it records no vsock device (snapshot: no device, \
             supported: one device fixed at boot)"
        );
    }

    let snapshot_kernel = runtime_versions.kernel_version.trim();
    let supported_kernel = supported_kernel_version.trim();
    if snapshot_kernel.is_empty() || snapshot_kernel == "unknown" {
        bail!(
            "vsock.required rejects snapshot: it records no usable kernel version \
             (snapshot: '{snapshot_kernel}', supported: '{supported_kernel}')"
        );
    }
    if supported_kernel.is_empty() || supported_kernel == "unknown" {
        bail!(
            "vsock.required rejects snapshot: this node records no supported kernel version \
             (snapshot: '{snapshot_kernel}', supported: '{supported_kernel}')"
        );
    }
    if snapshot_kernel != supported_kernel {
        bail!(
            "vsock.required rejects snapshot: kernel version mismatch \
             (snapshot: '{snapshot_kernel}', supported: '{supported_kernel}')"
        );
    }

    if !runtime_versions.vsock_relay {
        bail!(
            "vsock.required rejects snapshot: the guest vsock relay was not verified at capture \
             (snapshot: {}, supported: true)",
            runtime_versions.vsock_relay
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::vsock::VsockDevice;

    const SUPPORTED_KERNEL: &str = "6.18.0-preloop3";

    fn manifest() -> SandboxSnapshotManifest {
        let mut manifest = SandboxSnapshotManifest::for_test(4096, &[]);
        manifest.vsock = Some(VsockDevice::standard());
        manifest
    }

    fn versions(kernel_version: &str, vsock_relay: bool) -> SnapshotRuntimeVersions {
        SnapshotRuntimeVersions::new(
            kernel_version.to_string(),
            "1.16.1-preloop1".to_string(),
            "0.5.15".to_string(),
            "0.1.1".to_string(),
        )
        .with_vsock_relay(vsock_relay)
    }

    #[test]
    fn accepts_a_device_kernel_match_and_verified_relay() {
        ensure_snapshot_supported(
            true,
            SUPPORTED_KERNEL,
            &manifest(),
            &versions(SUPPORTED_KERNEL, true),
        )
        .expect("fully verified snapshot must pass");
    }

    #[test]
    fn rejects_snapshot_without_a_vsock_device() {
        let mut manifest = manifest();
        manifest.vsock = None;
        let error = ensure_snapshot_supported(
            true,
            SUPPORTED_KERNEL,
            &manifest,
            &versions(SUPPORTED_KERNEL, true),
        )
        .expect_err("device-less snapshot must be refused");
        let message = error.to_string();
        assert!(message.contains("no vsock device"), "{message}");
        assert!(message.contains("no device"), "{message}");
    }

    #[test]
    fn rejects_snapshot_from_another_kernel() {
        let error = ensure_snapshot_supported(
            true,
            SUPPORTED_KERNEL,
            &manifest(),
            &versions("6.12.33-pvm", true),
        )
        .expect_err("kernel mismatch must be refused");
        let message = error.to_string();
        assert!(message.contains("kernel version mismatch"), "{message}");
        assert!(message.contains("6.12.33-pvm"), "{message}");
        assert!(message.contains(SUPPORTED_KERNEL), "{message}");
    }

    #[test]
    fn rejects_snapshot_with_unknown_kernel_version() {
        for kernel in ["", "unknown"] {
            let error = ensure_snapshot_supported(
                true,
                SUPPORTED_KERNEL,
                &manifest(),
                &versions(kernel, true),
            )
            .expect_err("unrecorded kernel version must be refused");
            assert!(
                error.to_string().contains("no usable kernel version"),
                "{error}"
            );
        }
    }

    #[test]
    fn rejects_node_without_a_supported_kernel_version() {
        let error = ensure_snapshot_supported(
            true,
            "unknown",
            &manifest(),
            &versions(SUPPORTED_KERNEL, true),
        )
        .expect_err("a node that cannot name its kernel must refuse");
        assert!(
            error.to_string().contains("no supported kernel version"),
            "{error}"
        );
    }

    #[test]
    fn rejects_snapshot_without_a_verified_relay() {
        let error = ensure_snapshot_supported(
            true,
            SUPPORTED_KERNEL,
            &manifest(),
            &versions(SUPPORTED_KERNEL, false),
        )
        .expect_err("missing relay proof must be refused");
        let message = error.to_string();
        assert!(message.contains("relay was not verified"), "{message}");
        assert!(message.contains("snapshot: false"), "{message}");
    }

    #[test]
    fn required_off_accepts_anything() {
        let mut manifest = manifest();
        manifest.vsock = None;
        ensure_snapshot_supported(false, "unknown", &manifest, &versions("unknown", false))
            .expect("optional vsock must not gate any snapshot");
    }
}
