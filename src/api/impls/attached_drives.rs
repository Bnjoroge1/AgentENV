use std::collections::HashSet;
use std::path::PathBuf;

use crate::image::ImageResolver;
use crate::sandbox::{
    managed_fc_drive_id, validate_drive_id, validate_mount_path, validate_sub_path, ExtraDrive,
};
use agentenv_http_server::models;
use agentenv_http_server::types::Nullable;

const MIB: u64 = 1024 * 1024;

/// Resolved attached drive with its ExtraDrive definition and optional raw source image config.
#[derive(Debug)]
pub(super) struct ResolvedAttachedDrive {
    pub drive: ExtraDrive,
    /// Raw image config JSON from the source image.
    pub raw_config: Option<serde_json::Value>,
}

struct PendingAttachedDrive {
    drive_id: String,
    read_only: bool,
    mount_path: PathBuf,
    sub_path: Option<PathBuf>,
    virtual_size: Option<u64>,
    source: PendingSource,
}

/// A drive source that still needs resolution into an `ExtraDrive`.
enum PendingSource {
    /// OCI image ref → resolved into an OverlayBD image config by the resolver.
    Image(String),
    /// Managed drive resource UUID → resolved to a backing device by the drive
    /// backend when the sandbox starts. No host path crosses the API boundary.
    Managed(String),
}

/// Resolves attached drive declarations into `ResolvedAttachedDrive` values ready for sandbox launch.
///
/// Exactly one source is accepted per drive: an OCI `image` reference or a
/// managed-drive resource `driveID`. A managed attachment's top-level
/// `driveID` must name the same resource as `source.driveID`, so a caller
/// cannot attach one resource while mounting it under another identity.
pub(super) async fn resolve_attached_drives(
    drives: &[models::AttachedDrive],
    image_resolver: &ImageResolver,
) -> Result<Vec<ResolvedAttachedDrive>, models::Error> {
    let mut pending = Vec::with_capacity(drives.len());
    let mut drive_ids = HashSet::new();
    let mut mount_paths = HashSet::new();

    for drive in drives {
        let drive_id = drive.drive_id.trim();
        if drive_id.is_empty() {
            return Err(bad_request(anyhow::anyhow!(
                "attached drive driveID must not be empty"
            )));
        }

        let source = match &drive.source {
            Nullable::Present(source) => source,
            Nullable::Null => {
                return Err(models::Error::new(
                    400,
                    format!(
                        "attached drive '{drive_id}' source requires exactly one of image or driveID"
                    ),
                ));
            }
        };
        let image = source.image.as_deref().unwrap_or("").trim();
        let managed_drive_id = source.drive_id.as_deref().unwrap_or("").trim();
        let source = match (image.is_empty(), managed_drive_id.is_empty()) {
            (false, true) => {
                validate_drive_id(drive_id).map_err(bad_request)?;
                PendingSource::Image(image.to_string())
            }
            (true, false) => {
                // Managed IDs are resource UUIDs, not Firecracker ids; the
                // derived Firecracker id is validated/generated separately.
                if drive_id != managed_drive_id {
                    return Err(models::Error::new(
                        400,
                        format!(
                            "attached drive '{drive_id}' driveID must equal source.driveID '{managed_drive_id}'"
                        ),
                    ));
                }
                managed_fc_drive_id(managed_drive_id).map_err(bad_request)?;
                if drive.disk_size_mb.is_some() {
                    return Err(models::Error::new(
                        400,
                        format!(
                            "attached drive '{drive_id}' diskSizeMB is not supported for managed drives; size is fixed when the drive resource is created"
                        ),
                    ));
                }
                PendingSource::Managed(managed_drive_id.to_string())
            }
            _ => {
                return Err(models::Error::new(
                    400,
                    format!(
                        "attached drive '{drive_id}' source requires exactly one of image or driveID"
                    ),
                ));
            }
        };

        if !drive_ids.insert(drive_id.to_string()) {
            return Err(models::Error::new(
                400,
                format!("duplicate attached drive driveID: {drive_id}"),
            ));
        }

        let mount_path = drive
            .mount_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| ExtraDrive::default_mount_path(drive_id));
        validate_mount_path(&mount_path).map_err(bad_request)?;
        let sub_path = drive
            .sub_path
            .as_deref()
            .map(validate_sub_path)
            .transpose()
            .map_err(bad_request)?;
        if !mount_paths.insert(mount_path.clone()) {
            return Err(models::Error::new(
                400,
                format!(
                    "duplicate attached drive mountPath: {}",
                    mount_path.display()
                ),
            ));
        }
        // In cold launches, ExtraDrive::virtual_size carries the optional API
        // target size. The source image's actual/base size is resolved by the
        // ublk daemon because prepare_extra_drives(Fresh) passes known=None.
        let virtual_size = virtual_size_from_disk_size_mb(drive.disk_size_mb)?;

        pending.push(PendingAttachedDrive {
            drive_id: drive_id.to_string(),
            read_only: drive.read_only.unwrap_or(true),
            mount_path,
            sub_path,
            virtual_size,
            source,
        });
    }

    // Resolve only OCI-image drives; managed drives resolve to their backing
    // device through the drive backend at sandbox start, not here.
    let resolved_images = futures::future::try_join_all(pending.iter().map(|drive| async move {
        match &drive.source {
            PendingSource::Image(image) => image_resolver
                .resolve(image)
                .await
                .map(|resolved| Some((resolved.overlaybd_config_path, resolved.raw_config)))
                .map_err(|err| {
                    models::Error::new(
                        if err.is_user_error() { 400 } else { 500 },
                        format!(
                            "resolve attached drive '{}' image '{}': {err:#}",
                            drive.drive_id, image
                        ),
                    )
                }),
            PendingSource::Managed(_) => Ok(None),
        }
    }))
    .await?;

    let mut resolved = Vec::with_capacity(pending.len());
    for (drive, resolved_image) in pending.into_iter().zip(resolved_images) {
        let extra_drive = match drive.source {
            PendingSource::Managed(resource_id) => ExtraDrive::try_new_managed(
                resource_id,
                drive.read_only,
                drive.mount_path,
                drive.sub_path,
            )
            .map_err(bad_request)?,
            PendingSource::Image(_) => {
                let (image_config_path, raw_config) =
                    resolved_image.expect("image drives always resolve");
                let mut extra_drive = ExtraDrive::try_new_overlaybd_with_mount_path(
                    drive.drive_id,
                    image_config_path,
                    drive.read_only,
                    drive.mount_path,
                    drive.sub_path,
                )
                .map_err(bad_request)?;
                if let Some(virtual_size) = drive.virtual_size {
                    extra_drive = extra_drive
                        .try_with_virtual_size(virtual_size)
                        .map_err(bad_request)?;
                }
                resolved.push(ResolvedAttachedDrive {
                    drive: extra_drive,
                    raw_config,
                });
                continue;
            }
        };
        resolved.push(ResolvedAttachedDrive {
            drive: extra_drive,
            raw_config: None,
        });
    }

    validate_managed_drive_records(&resolved).await?;
    Ok(resolved)
}

fn drive_api_error(error: crate::drive::DriveError) -> models::Error {
    models::Error::new(i32::from(error.status_code()), error.to_string())
}

/// Fail before any sandbox/VM work when a managed resource is missing or not
/// attachable. The backend remains the authority at reservation time; this is
/// the client-facing check that turns an unknown ID into 404 and a busy drive
/// into 409 instead of surfacing a start-time failure.
async fn validate_managed_drive_records(
    drives: &[ResolvedAttachedDrive],
) -> Result<(), models::Error> {
    let managed_ids: Vec<&str> = drives
        .iter()
        .filter_map(|drive| drive.drive.managed_drive_id())
        .collect();
    if managed_ids.is_empty() || !crate::cfg::ConfigManager::global_config().drive.enabled() {
        return Ok(());
    }
    let manager = crate::drive::DriveManager::global().map_err(drive_api_error)?;
    for drive_id in managed_ids {
        let record = manager.get(drive_id).await.map_err(drive_api_error)?;
        if record.state != crate::drive::DriveState::Ready {
            return Err(models::Error::new(
                409,
                format!(
                    "managed drive '{drive_id}' is {} and cannot be attached",
                    record.state.as_str()
                ),
            ));
        }
    }
    Ok(())
}

fn bad_request(err: anyhow::Error) -> models::Error {
    models::Error::new(400, err.to_string())
}

fn virtual_size_from_disk_size_mb(disk_size_mb: Option<u32>) -> Result<Option<u64>, models::Error> {
    let Some(disk_size_mb) = disk_size_mb else {
        return Ok(None);
    };
    if disk_size_mb < 1024 || !disk_size_mb.is_multiple_of(1024) {
        return Err(models::Error::new(
            400,
            "attached drive diskSizeMB must be at least 1024 and divisible by 1024".to_string(),
        ));
    }
    u64::from(disk_size_mb)
        .checked_mul(MIB)
        .map(Some)
        .ok_or_else(|| {
            models::Error::new(400, "attached drive diskSizeMB overflows bytes".to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::AppConfig;
    use tempfile::TempDir;

    const MANAGED_ID: &str = "00000000-0000-4000-8000-000000000001";

    fn test_resolver(temp: &TempDir) -> ImageResolver {
        let config = AppConfig {
            deps_path: temp.path().join("deps"),
            ..AppConfig::default()
        };
        ImageResolver::new(&config)
    }

    fn drive(
        drive_id: &str,
        source: models::AttachedDriveSource,
        read_only: Option<bool>,
        mount_path: Option<&str>,
    ) -> models::AttachedDrive {
        drive_with_sub_path_and_disk_size(drive_id, source, read_only, mount_path, None, None)
    }

    fn drive_with_sub_path(
        drive_id: &str,
        source: models::AttachedDriveSource,
        read_only: Option<bool>,
        mount_path: Option<&str>,
        sub_path: Option<&str>,
    ) -> models::AttachedDrive {
        drive_with_sub_path_and_disk_size(drive_id, source, read_only, mount_path, sub_path, None)
    }

    fn drive_with_sub_path_and_disk_size(
        drive_id: &str,
        source: models::AttachedDriveSource,
        read_only: Option<bool>,
        mount_path: Option<&str>,
        sub_path: Option<&str>,
        disk_size_mb: Option<u32>,
    ) -> models::AttachedDrive {
        models::AttachedDrive {
            drive_id: drive_id.to_string(),
            read_only,
            mount_path: mount_path.map(ToString::to_string),
            sub_path: sub_path.map(ToString::to_string),
            disk_size_mb,
            source: Nullable::Present(source),
        }
    }

    fn source_image(image_ref: &str) -> models::AttachedDriveSource {
        models::AttachedDriveSource {
            image: Some(image_ref.to_string()),
            drive_id: None,
        }
    }

    fn source_managed(drive_id: &str) -> models::AttachedDriveSource {
        models::AttachedDriveSource {
            image: None,
            drive_id: Some(drive_id.to_string()),
        }
    }

    #[tokio::test]
    async fn rejects_missing_source() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let err = resolve_attached_drives(
            &[drive(
                "data",
                models::AttachedDriveSource::new(),
                None,
                None,
            )],
            &resolver,
        )
        .await
        .expect_err("blank source should fail");

        assert_eq!(err.code, 400);
        assert!(err.message.contains("requires exactly one"));
    }

    #[tokio::test]
    async fn rejects_duplicates_and_invalid_mount_paths() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        // duplicate_id and duplicate_mount checks fire in the first-pass loop,
        // before image resolution, so a placeholder image ref is sufficient.
        let duplicate_id = resolve_attached_drives(
            &[
                drive("data", source_image("img"), None, None),
                drive("data", source_image("img"), None, Some("/mnt/other")),
            ],
            &resolver,
        )
        .await
        .expect_err("duplicate id should fail");
        assert!(duplicate_id
            .message
            .contains("duplicate attached drive driveID"));

        let duplicate_mount = resolve_attached_drives(
            &[
                drive("data", source_image("img"), None, Some("/mnt/shared")),
                drive("logs", source_image("img"), None, Some("/mnt/shared")),
            ],
            &resolver,
        )
        .await
        .expect_err("duplicate mount should fail");
        assert!(duplicate_mount
            .message
            .contains("duplicate attached drive mountPath"));

        // mount_path validation fires before source validation.
        let invalid_mount = resolve_attached_drives(
            &[drive("data", source_image("img"), None, Some("/proc/data"))],
            &resolver,
        )
        .await
        .expect_err("reserved mount path should fail");
        assert!(invalid_mount.message.contains("reserved path"));
    }

    #[test]
    fn sub_path_validation() {
        use crate::sandbox::validate_sub_path;
        // Valid values pass through unchanged.
        assert_eq!(
            validate_sub_path("workspace/data").expect("valid sub_path"),
            PathBuf::from("workspace/data"),
        );
    }

    #[tokio::test]
    async fn rejects_invalid_sub_paths() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        // Strict mode: empty / whitespace-padded values are *not* normalised
        // into "absent"; they are rejected with 400 unchanged.
        let cases: &[(Option<&str>, &str)] = &[
            (Some(""), "subPath must not be empty"),
            (Some("   "), "whitespace"),
            (Some(" workspace/data "), "whitespace"),
            (Some("/workspace/data"), "relative"),
            (Some("workspace/../etc"), "'..'"),
            // ':' must be rejected: it is the cmdline separator in
            // `agentenv_drives=vd<letter>:<mountPath>[:<subPath>]`.
            (Some("workspace:data"), "colons"),
        ];

        for (input, needle) in cases {
            let err = resolve_attached_drives(
                &[drive_with_sub_path(
                    "data",
                    source_image("img"),
                    None,
                    None,
                    *input,
                )],
                &resolver,
            )
            .await
            .expect_err(&format!("sub_path {input:?} should fail"));
            assert_eq!(err.code, 400, "sub_path {input:?}");
            assert!(
                err.message.contains(needle),
                "sub_path {input:?}: expected message to contain {needle:?}, got {:?}",
                err.message,
            );
        }
    }

    #[test]
    fn disk_size_mb_validation() {
        assert_eq!(
            virtual_size_from_disk_size_mb(None).expect("omitted size should pass"),
            None,
        );
        assert_eq!(
            virtual_size_from_disk_size_mb(Some(2048)).expect("valid size should pass"),
            Some(2048 * MIB),
        );

        for disk_size_mb in [0, 512, 1536] {
            let err = virtual_size_from_disk_size_mb(Some(disk_size_mb))
                .expect_err("invalid disk size should fail");
            assert_eq!(err.code, 400);
            assert!(err.message.contains("diskSizeMB"));
        }
    }

    #[tokio::test]
    async fn rejects_invalid_disk_size_mb_before_image_resolution() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        for disk_size_mb in [0, 512, 1536] {
            let err = resolve_attached_drives(
                &[drive_with_sub_path_and_disk_size(
                    "data",
                    source_image("img"),
                    None,
                    None,
                    None,
                    Some(disk_size_mb),
                )],
                &resolver,
            )
            .await
            .expect_err("invalid disk size should fail before image resolution");
            assert_eq!(err.code, 400);
            assert!(err.message.contains("diskSizeMB"));
        }
    }

    #[tokio::test]
    async fn managed_drive_resolves_to_resource_without_a_host_path() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let resolved = resolve_attached_drives(
            &[drive(MANAGED_ID, source_managed(MANAGED_ID), None, None)],
            &resolver,
        )
        .await
        .expect("managed drive should resolve");

        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].raw_config.is_none());
        let drive = &resolved[0].drive;
        assert_eq!(drive.managed_drive_id(), Some(MANAGED_ID));
        assert_eq!(drive.drive_id(), "managed_00000000000040008000000000000001");
        assert_eq!(
            drive.mount_path(),
            std::path::Path::new("/mnt/00000000-0000-4000-8000-000000000001")
        );
        assert!(
            drive.read_only(),
            "managed attachments default to read-only"
        );
    }

    #[tokio::test]
    async fn managed_drive_keeps_explicit_mount_and_writable_flag() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let resolved = resolve_attached_drives(
            &[drive(
                MANAGED_ID,
                source_managed(MANAGED_ID),
                Some(false),
                Some("/workspace/scratch"),
            )],
            &resolver,
        )
        .await
        .expect("managed drive should resolve");

        let drive = &resolved[0].drive;
        assert!(!drive.read_only());
        assert_eq!(
            drive.mount_path(),
            std::path::Path::new("/workspace/scratch")
        );
    }

    #[tokio::test]
    async fn attached_drive_accepts_a_real_backend_uuid_verbatim() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        // Mirrors the exact identifier the drive backend generates on POST
        // /drives: a canonical hyphenated UUID, not a short display label.
        let drive_id = crate::drive::DriveId::new().to_string();
        assert_eq!(drive_id.len(), 36);

        let resolved = resolve_attached_drives(
            &[drive(
                &drive_id,
                source_managed(&drive_id),
                Some(false),
                None,
            )],
            &resolver,
        )
        .await
        .expect("a real managed drive UUID must attach");

        assert_eq!(
            resolved[0].drive.managed_drive_id(),
            Some(drive_id.as_str())
        );
        assert_eq!(
            resolved[0].drive.mount_path(),
            std::path::Path::new(&format!("/mnt/{drive_id}"))
        );
        assert_eq!(
            resolved[0].drive.drive_id().to_string(),
            crate::sandbox::managed_fc_drive_id(&drive_id).unwrap()
        );
    }

    #[tokio::test]
    async fn managed_drive_requires_matching_top_level_id() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let err = resolve_attached_drives(
            &[drive("other", source_managed(MANAGED_ID), None, None)],
            &resolver,
        )
        .await
        .expect_err("top-level driveID must equal source.driveID");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("must equal source.driveID"));
    }

    #[tokio::test]
    async fn managed_drive_rejects_malformed_uuid() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let err = resolve_attached_drives(
            &[drive(
                "not-a-uuid",
                source_managed("not-a-uuid"),
                None,
                None,
            )],
            &resolver,
        )
        .await
        .expect_err("non-UUID managed id must fail");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("must be a UUID"));
    }

    #[tokio::test]
    async fn managed_drive_rejects_upper_case_uuid() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let upper = "0A1B2C3D-4E5F-4A6B-8C7D-0E1F2A3B4C5D".to_owned();

        let err = resolve_attached_drives(
            &[drive(&upper, source_managed(&upper), None, None)],
            &resolver,
        )
        .await
        .expect_err("managed UUID must be canonical");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("canonical"));
    }

    #[tokio::test]
    async fn managed_drive_rejects_disk_size_mb() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);

        let err = resolve_attached_drives(
            &[drive_with_sub_path_and_disk_size(
                MANAGED_ID,
                source_managed(MANAGED_ID),
                None,
                None,
                None,
                Some(2048),
            )],
            &resolver,
        )
        .await
        .expect_err("managed drives must reject diskSizeMB");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("diskSizeMB is not supported"));
    }

    #[tokio::test]
    async fn managed_drives_reject_duplicate_ids_and_mounts() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let second = "00000000-0000-4000-8000-000000000002";

        let duplicate_id = resolve_attached_drives(
            &[
                drive(MANAGED_ID, source_managed(MANAGED_ID), None, None),
                drive(
                    MANAGED_ID,
                    source_managed(MANAGED_ID),
                    None,
                    Some("/mnt/other"),
                ),
            ],
            &resolver,
        )
        .await
        .expect_err("duplicate managed id should fail");
        assert!(duplicate_id
            .message
            .contains("duplicate attached drive driveID"));

        let duplicate_mount = resolve_attached_drives(
            &[
                drive(
                    MANAGED_ID,
                    source_managed(MANAGED_ID),
                    None,
                    Some("/mnt/shared"),
                ),
                drive(second, source_managed(second), None, Some("/mnt/shared")),
            ],
            &resolver,
        )
        .await
        .expect_err("duplicate managed mount should fail");
        assert!(duplicate_mount
            .message
            .contains("duplicate attached drive mountPath"));
    }
}
