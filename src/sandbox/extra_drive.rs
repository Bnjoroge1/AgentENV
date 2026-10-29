use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use overlaybd::config::UpperMode;
use tracing::warn;
use uvm_ublk_daemon::CreateOverlaybdRuntimeDeviceRequest;

use crate::drive::DriveManager;
use crate::sandbox::ublk::{OverlaybdRuntimeHandle, UblkDeviceManager};
use crate::types::{validate_managed_drive_ids, ExtraDrive};

#[derive(Clone, Debug)]
pub(crate) struct DriveMount {
    pub(crate) drive_id: String,
    pub(crate) attachment_path: PathBuf,
    pub(crate) read_only: bool,
    /// Firecracker cache policy for managed drives; `None` for OverlayBD
    /// drives, which run under the daemon's own policy.
    pub(crate) cache_type: Option<firecracker_client::models::drive::CacheType>,
    /// Whether Firecracker opens the backing file with O_DIRECT. Managed
    /// drives are block devices, so direct I/O is safe and avoids double
    /// caching; OverlayBD ublk devices use true as well.
    pub(crate) direct: bool,
}

pub(crate) struct PreparedDrives {
    mounts: Vec<DriveMount>,
    cleanup_paths: Vec<PathBuf>,
    runtimes: Vec<OverlaybdRuntimeHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtraDrivePrepareMode {
    Fresh { allow_shrink: bool },
    Resume,
}

impl ExtraDrivePrepareMode {
    fn device_sizes(self, drive: &ExtraDrive) -> (Option<u64>, Option<u64>) {
        match self {
            Self::Fresh { .. } => {
                // For fresh launches, virtual_size mirrors rootfs_virtual_size:
                // it is the optional API-requested target size. The source/base
                // size is intentionally left unknown so the daemon can read it.
                (drive.virtual_size(), None)
            }
            Self::Resume => {
                // For resume/snapshot-backed launches, virtual_size is the
                // known actual block-device size recorded in snapshot metadata.
                (drive.virtual_size(), drive.virtual_size())
            }
        }
    }

    fn allow_shrink(self) -> bool {
        match self {
            Self::Fresh { allow_shrink } => allow_shrink,
            Self::Resume => false,
        }
    }
}

impl PreparedDrives {
    pub(crate) fn into_parts(self) -> (Vec<DriveMount>, Vec<OverlaybdRuntimeHandle>) {
        (self.mounts, self.runtimes)
    }

    async fn cleanup(self) {
        for runtime in self.runtimes {
            if let Err(err) = UblkDeviceManager::global()
                .release_device(&runtime.device)
                .await
            {
                warn!(
                    error = %err,
                    "failed to delete prepared extra drive device during rollback"
                );
            }
        }

        for path in self.cleanup_paths {
            if let Err(err) = fs::remove_file(&path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to remove prepared extra drive attachment during rollback"
                    );
                }
            }
        }
    }
}

/// Prepares each drive with the mode `mode` returns for its index.
pub(crate) async fn prepare_extra_drives(
    extra_drives: &[ExtraDrive],
    sandbox_id: &str,
    global_config_path: &Path,
    sandbox_work_dir: &Path,
    runtime_upper_mode: UpperMode,
    mode: impl Fn(usize) -> ExtraDrivePrepareMode,
) -> Result<PreparedDrives> {
    let mut mounts = Vec::with_capacity(extra_drives.len());
    let mut cleanup_paths = Vec::with_capacity(extra_drives.len());
    let mut runtimes = Vec::with_capacity(extra_drives.len());

    for (index, drive) in extra_drives.iter().enumerate() {
        // Managed drives bypass OverlayBD/ublk: the drive backend owns the
        // backing device and resolves its engine path. `reserve` is atomic and
        // idempotent for the same (drive, sandbox) pair, so the same call
        // re-resolves a retained reservation when a paused sandbox resumes.
        if let ExtraDrive::Managed {
            drive_id,
            fc_drive_id,
            read_only,
            ..
        } = drive
        {
            validate_managed_drive_ids(drive_id, fc_drive_id)?;
            // Preserve the typed backend error through the launch context chain
            // so the API can map NotFound/Conflict to 4xx instead of a blanket
            // 500. Never embed a host path in the surfaced message.
            let manager = DriveManager::global()
                .map_err(anyhow::Error::new)
                .with_context(|| format!("managed drive '{drive_id}' is unavailable"))?;
            let lease = manager
                .reserve(drive_id, sandbox_id, *read_only)
                .await
                .map_err(anyhow::Error::new)
                .with_context(|| format!("reserve managed drive '{drive_id}'"))?;
            anyhow::ensure!(
                lease.drive_id.as_str() == drive_id.as_str(),
                "managed drive backend returned a different drive id for '{drive_id}'"
            );
            anyhow::ensure!(
                lease.read_only == *read_only,
                "managed drive '{drive_id}' reservation read_only={} does not match attachment read_only={read_only}",
                lease.read_only
            );
            anyhow::ensure!(
                lease.backing_path.is_absolute(),
                "managed drive '{drive_id}' resolved to a non-absolute backing path"
            );
            // Slot-restored drives inherit a writable virtio-block flag from
            // the snapshot placeholder. Only host-enforced LUKS read-only
            // prevents a guest-root writer from bypassing the guest `ro`
            // mount, so fail closed for unencrypted read-only attachments.
            if lease.read_only && !lease.encrypted {
                return Err(anyhow::Error::new(crate::drive::DriveError::Invalid(
                    format!(
                        "read-only managed drive '{drive_id}' must be encrypted: the host cannot enforce read-only on an unencrypted backing device"
                    ),
                )));
            }
            mounts.push(DriveMount {
                drive_id: fc_drive_id.clone(),
                attachment_path: lease.backing_path.clone(),
                read_only: lease.read_only,
                // Writable managed drives must flush through to the backing
                // device; read-only devices keep Firecracker's default.
                cache_type: (!lease.read_only)
                    .then_some(firecracker_client::models::drive::CacheType::Writeback),
                direct: true,
            });
            continue;
        }

        let mode = mode(index);
        let result = async {
            let runtime_dir = drive.runtime_dir(sandbox_work_dir);
            let (requested_virtual_size, known_source_virtual_size) = mode.device_sizes(drive);
            let allow_shrink = mode.allow_shrink();
            let runtime_device = UblkDeviceManager::global()
                .create_overlaybd_runtime_device(CreateOverlaybdRuntimeDeviceRequest {
                    source_image_config: drive
                        .image_config_path()
                        .expect("overlaybd drive always has an image config"),
                    global_config: global_config_path,
                    runtime_dir: &runtime_dir,
                    read_only: drive.read_only(),
                    runtime_upper_mode,
                    requested_virtual_size,
                    known_source_virtual_size,
                    allow_shrink,
                })
                .await
                .context("create overlaybd extra drive runtime device")?;
            let symlink_name = drive.attachment_symlink_name();
            let symlink_path = sandbox_work_dir.join(&symlink_name);
            let device_path = runtime_device.device.device_path().to_path_buf();
            let symlink_result = std::os::unix::fs::symlink(&device_path, &symlink_path)
                .with_context(|| {
                    format!(
                        "symlink extra drive {} -> {}",
                        symlink_path.display(),
                        device_path.display()
                    )
                });
            if let Err(err) = symlink_result {
                if let Err(release_err) = UblkDeviceManager::global()
                    .release_device(&runtime_device.device)
                    .await
                {
                    warn!(
                        error = %release_err,
                        "failed to release extra drive ublk device after symlink failure"
                    );
                }
                return Err(err);
            }
            Ok::<_, anyhow::Error>((
                runtime_device.device,
                runtime_device.image_config_path,
                runtime_device.actual_virtual_size,
                symlink_name,
                symlink_path,
            ))
        }
        .await;

        match result {
            Ok((
                device,
                runtime_image_config_path,
                actual_virtual_size,
                symlink_name,
                symlink_path,
            )) => {
                mounts.push(DriveMount {
                    drive_id: drive.drive_id().to_string(),
                    attachment_path: PathBuf::from(symlink_name),
                    read_only: drive.read_only(),
                    cache_type: None,
                    direct: true,
                });
                cleanup_paths.push(symlink_path);
                runtimes.push(OverlaybdRuntimeHandle {
                    device,
                    image_config_path: runtime_image_config_path,
                    actual_virtual_size,
                });
            }
            Err(err) => {
                let prepared = PreparedDrives {
                    mounts,
                    cleanup_paths,
                    runtimes,
                };
                prepared.cleanup().await;
                return Err(err);
            }
        }
    }

    Ok(PreparedDrives {
        mounts,
        cleanup_paths,
        runtimes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANAGED_ID: &str = "00000000-0000-4000-8000-000000000001";

    #[test]
    fn managed_drive_derives_a_firecracker_safe_id() {
        let drive = ExtraDrive::try_new_managed(
            MANAGED_ID,
            true,
            ExtraDrive::default_mount_path(MANAGED_ID),
            None::<PathBuf>,
        )
        .expect("managed drive should parse");

        assert_eq!(drive.drive_id(), "managed_00000000000040008000000000000001");
        assert_eq!(drive.managed_drive_id(), Some(MANAGED_ID));
        assert!(drive.is_managed());
        assert_eq!(
            drive.mount_path(),
            Path::new("/mnt/00000000-0000-4000-8000-000000000001")
        );
        assert!(drive.read_only());
        assert!(drive.image_config_path().is_none());
        assert_eq!(drive.virtual_size(), None);
        assert!(!drive.is_volume());
    }

    #[test]
    fn managed_drive_rejects_non_uuid_ids() {
        for drive_id in ["data", "not-a-uuid", ""] {
            let err = ExtraDrive::try_new_managed(
                drive_id,
                true,
                ExtraDrive::default_mount_path("managed"),
                None::<PathBuf>,
            )
            .expect_err("managed drive id must be a canonical UUID");
            assert!(
                err.to_string().contains("must be a UUID"),
                "unexpected error for {drive_id:?}: {err}"
            );
        }
    }

    #[test]
    fn managed_drive_rejects_non_canonical_uuid() {
        for drive_id in [
            "0A1B2C3D-4E5F-4A6B-8C7D-0E1F2A3B4C5D".to_owned(),
            MANAGED_ID.replace('-', ""),
        ] {
            let err = ExtraDrive::try_new_managed(
                &drive_id,
                true,
                ExtraDrive::default_mount_path("managed"),
                None::<PathBuf>,
            )
            .expect_err("managed drive id must be canonical");
            assert!(
                err.to_string().contains("canonical"),
                "unexpected error for {drive_id:?}: {err}"
            );
        }
    }

    #[test]
    fn managed_drive_rejects_virtual_size_overrides() {
        let drive = ExtraDrive::try_new_managed(
            MANAGED_ID,
            true,
            ExtraDrive::default_mount_path(MANAGED_ID),
            None::<PathBuf>,
        )
        .expect("managed drive should parse");

        let err = drive
            .try_with_virtual_size(1024)
            .expect_err("managed size is fixed at resource creation");
        assert!(err.to_string().contains("does not support a virtual size"));
    }

    #[test]
    fn managed_drive_rejects_inconsistent_persisted_firecracker_id() {
        let err = validate_managed_drive_ids(MANAGED_ID, "managed_other")
            .expect_err("persisted fc id must be the deterministic derivation");
        assert!(err.to_string().contains("inconsistent"));

        validate_managed_drive_ids(MANAGED_ID, "managed_00000000000040008000000000000001")
            .expect("matching derivation must validate");
    }

    #[test]
    fn managed_drive_mount_path_is_validated_like_other_drives() {
        let err = ExtraDrive::try_new_managed(MANAGED_ID, true, "/proc/data", None::<PathBuf>)
            .expect_err("reserved mount path should fail");
        assert!(err.to_string().contains("reserved path"));
    }

    #[test]
    fn extra_drive_prepare_mode_maps_virtual_size_by_launch_phase() {
        let drive_without_size = ExtraDrive::try_new_overlaybd("data", "/tmp/image.json", true)
            .expect("drive should parse");
        assert_eq!(
            ExtraDrivePrepareMode::Fresh {
                allow_shrink: false
            }
            .device_sizes(&drive_without_size),
            (None, None)
        );
        assert_eq!(
            ExtraDrivePrepareMode::Resume.device_sizes(&drive_without_size),
            (None, None)
        );

        let sized = drive_without_size
            .try_with_virtual_size(2 * 1024 * 1024 * 1024)
            .expect("virtual size should parse");

        assert_eq!(
            ExtraDrivePrepareMode::Fresh { allow_shrink: true }.device_sizes(&sized),
            (Some(2 * 1024 * 1024 * 1024), None)
        );
        assert_eq!(
            ExtraDrivePrepareMode::Resume.device_sizes(&sized),
            (Some(2 * 1024 * 1024 * 1024), Some(2 * 1024 * 1024 * 1024))
        );
    }
}
