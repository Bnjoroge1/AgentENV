use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::image::ImageResolver;
use crate::sandbox::{validate_drive_id, validate_mount_path, validate_sub_path, ExtraDrive};
use agentenv_http_server::models;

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
    /// Absolute host path → attached raw, no resolution needed.
    Raw {
        host_path: PathBuf,
        cache_type: Option<firecracker_client::models::drive::CacheType>,
    },
}

/// Resolves attached drive declarations into `ResolvedAttachedDrive` values ready for sandbox launch.
pub(super) async fn resolve_attached_drives(
    drives: &[models::AttachedDrive],
    image_resolver: &ImageResolver,
    raw_drive_root: Option<&Path>,
) -> Result<Vec<ResolvedAttachedDrive>, models::Error> {
    let mut pending = Vec::with_capacity(drives.len());
    let mut drive_ids = HashSet::new();
    let mut mount_paths = HashSet::new();

    for drive in drives {
        let drive_id = drive.drive_id.trim();
        validate_drive_id(drive_id).map_err(bad_request)?;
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

        let image = drive.source.image.as_deref().unwrap_or("").trim();
        let host_path = drive.source.host_path.as_deref().unwrap_or("").trim();
        let source = match (image.is_empty(), host_path.is_empty()) {
            (false, true) => PendingSource::Image(image.to_string()),
            (true, false) => {
                let cache_type = parse_cache_type(drive.cache_type.as_deref(), drive_id)?;
                let host_path = validate_raw_host_path(host_path, raw_drive_root, drive_id)?;
                PendingSource::Raw {
                    host_path,
                    cache_type,
                }
            }
            _ => {
                return Err(models::Error::new(
                    400,
                    format!(
                        "attached drive '{drive_id}' source requires exactly one of image or hostPath"
                    ),
                ));
            }
        };

        pending.push(PendingAttachedDrive {
            drive_id: drive_id.to_string(),
            read_only: drive.read_only.unwrap_or(true),
            mount_path,
            sub_path,
            virtual_size,
            source,
        });
    }

    // Resolve only the OCI-image drives; raw host-path drives need no
    // resolution and are attached verbatim.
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
            PendingSource::Raw { .. } => Ok(None),
        }
    }))
    .await?;

    let mut resolved = Vec::with_capacity(pending.len());
    for (drive, resolved_image) in pending.into_iter().zip(resolved_images) {
        let extra_drive = match drive.source {
            PendingSource::Raw {
                host_path,
                cache_type,
            } => ExtraDrive::try_new_raw(
                drive.drive_id,
                host_path,
                drive.read_only,
                drive.mount_path,
                drive.sub_path,
                cache_type,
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

    Ok(resolved)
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

/// Validate a caller-supplied raw `hostPath` against the operator allowlist.
///
/// Raw drives are an operator-only escape hatch: the API caller names a host
/// file or block device, and AgentENV attaches it to Firecracker without
/// copying it or owning its lifecycle. Requiring an explicit, configured root
/// keeps that trust boundary from becoming "attach any file on the node":
///
/// - the path must be absolute and resolvable;
/// - its canonical form must be strictly inside `raw_drive_root` (so `..` and
///   symlinks cannot escape the allowlist);
/// - it must be a regular file or a block device, not a directory or socket.
///
/// Lifecycle ownership (marker/TTL or a managed-drive API with teardown) is
/// intentionally not implemented here; see the raw-drive PR's blocker notes.
fn validate_raw_host_path(
    host_path: &str,
    raw_drive_root: Option<&Path>,
    drive_id: &str,
) -> Result<PathBuf, models::Error> {
    let Some(root) = raw_drive_root else {
        return Err(models::Error::new(
            400,
            format!(
                "attached drive '{drive_id}' uses hostPath, but raw drives are disabled: \
                 set firecracker.rawDriveRoot (AENV_FIRECRACKER_RAW_DRIVE_ROOT) to the \
                 operator-owned directory that may contain raw drives"
            ),
        ));
    };
    let host_path = Path::new(host_path);
    if !host_path.is_absolute() {
        return Err(models::Error::new(
            400,
            format!("attached drive '{drive_id}' hostPath must be absolute"),
        ));
    }
    let root = root.canonicalize().map_err(|err| {
        models::Error::new(
            500,
            format!(
                "attached drive '{drive_id}' raw drive root {} is not accessible: {err}",
                root.display()
            ),
        )
    })?;
    let canonical = host_path.canonicalize().map_err(|err| {
        models::Error::new(
            400,
            format!(
                "attached drive '{drive_id}' hostPath {} is not accessible: {err}",
                host_path.display()
            ),
        )
    })?;
    if canonical == root || !canonical.starts_with(&root) {
        return Err(models::Error::new(
            400,
            format!(
                "attached drive '{drive_id}' hostPath must be inside the configured raw drive root {}",
                root.display()
            ),
        ));
    }
    let metadata = std::fs::metadata(&canonical).map_err(|err| {
        models::Error::new(
            400,
            format!(
                "attached drive '{drive_id}' hostPath {} is not accessible: {err}",
                canonical.display()
            ),
        )
    })?;
    let file_type = metadata.file_type();
    #[cfg(unix)]
    let supported = {
        use std::os::unix::fs::FileTypeExt;
        file_type.is_file() || file_type.is_block_device()
    };
    #[cfg(not(unix))]
    let supported = file_type.is_file();
    if !supported {
        return Err(models::Error::new(
            400,
            format!(
                "attached drive '{drive_id}' hostPath {} must be a regular file or block device",
                canonical.display()
            ),
        ));
    }
    Ok(canonical)
}

/// Parse an optional `cacheType` API value into a Firecracker cache policy.
/// Defaults to `Unsafe` (Firecracker's own default) when unset — the right
/// policy for a disposable job disk.
fn parse_cache_type(
    value: Option<&str>,
    drive_id: &str,
) -> Result<Option<firecracker_client::models::drive::CacheType>, models::Error> {
    use firecracker_client::models::drive::CacheType;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("unsafe") => Ok(Some(CacheType::Unsafe)),
        Some(v) if v.eq_ignore_ascii_case("writeback") => Ok(Some(CacheType::Writeback)),
        Some(v) => Err(models::Error::new(
            400,
            format!("attached drive '{drive_id}' cacheType must be Unsafe or Writeback, got '{v}'"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::AppConfig;
    use tempfile::TempDir;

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
        drive_with_sub_path(drive_id, source, read_only, mount_path, None)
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
            cache_type: None,
            source,
        }
    }

    fn source_image(image_ref: &str) -> models::AttachedDriveSource {
        models::AttachedDriveSource {
            image: Some(image_ref.to_string()),
            host_path: None,
        }
    }

    fn source_raw(host_path: &Path) -> models::AttachedDriveSource {
        models::AttachedDriveSource {
            image: None,
            host_path: Some(host_path.display().to_string()),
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
            None,
        )
        .await
        .expect_err("blank image should fail");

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
            None,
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
            None,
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
            None,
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
                None,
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
                None,
            )
            .await
            .expect_err("invalid disk size should fail before image resolution");
            assert_eq!(err.code, 400);
            assert!(err.message.contains("diskSizeMB"));
        }
    }

    #[tokio::test]
    async fn raw_drives_are_disabled_without_an_operator_root() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let backing = temp.path().join("job-disk.img");
        std::fs::write(&backing, b"disk").expect("write backing file");

        let err = resolve_attached_drives(
            &[drive("data", source_raw(&backing), None, None)],
            &resolver,
            None,
        )
        .await
        .expect_err("raw drives must be rejected when the allowlist is unset");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("firecracker.rawDriveRoot"));
    }

    #[tokio::test]
    async fn raw_drive_inside_the_configured_root_is_accepted() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let root = temp.path().join("raw");
        std::fs::create_dir_all(&root).expect("create root");
        let backing = root.join("job-disk.img");
        std::fs::write(&backing, b"disk").expect("write backing file");

        let resolved = resolve_attached_drives(
            &[drive("data", source_raw(&backing), None, None)],
            &resolver,
            Some(&root),
        )
        .await
        .expect("raw drive inside the allowlist should resolve");

        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].raw_config.is_none());
        assert!(matches!(
            resolved[0].drive,
            crate::sandbox::ExtraDrive::Raw { .. }
        ));
    }

    #[tokio::test]
    async fn raw_drive_outside_the_configured_root_is_rejected() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let root = temp.path().join("raw");
        std::fs::create_dir_all(&root).expect("create root");
        let outside = temp.path().join("outside.img");
        std::fs::write(&outside, b"disk").expect("write outside file");

        let err = resolve_attached_drives(
            &[drive("data", source_raw(&outside), None, None)],
            &resolver,
            Some(&root),
        )
        .await
        .expect_err("raw drives outside the allowlist must be rejected");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("inside the configured raw drive root"));
    }

    #[tokio::test]
    async fn raw_drive_must_not_be_a_directory() {
        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let root = temp.path().join("raw");
        let directory = root.join("job-disk");
        std::fs::create_dir_all(&directory).expect("create directory target");

        let err = resolve_attached_drives(
            &[drive("data", source_raw(&directory), None, None)],
            &resolver,
            Some(&root),
        )
        .await
        .expect_err("directories are not raw drives");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("regular file or block device"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn raw_drive_symlink_cannot_escape_the_configured_root() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().expect("tempdir");
        let resolver = test_resolver(&temp);
        let root = temp.path().join("raw");
        std::fs::create_dir_all(&root).expect("create root");
        let outside = temp.path().join("outside.img");
        std::fs::write(&outside, b"disk").expect("write outside file");
        let link = root.join("escape.img");
        symlink(&outside, &link).expect("create symlink");

        let err = resolve_attached_drives(
            &[drive("data", source_raw(&link), None, None)],
            &resolver,
            Some(&root),
        )
        .await
        .expect_err("a symlink escaping the allowlist must be rejected");
        assert_eq!(err.code, 400);
        assert!(err.message.contains("inside the configured raw drive root"));
    }
}
