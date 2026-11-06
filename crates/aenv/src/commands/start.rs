use crate::client::sandboxes::{AttachedDrive, AttachedDriveSource};
use crate::client::{volumes::validate_volume_reference, Client};
use anyhow::{Context, Result};
use clap::Args as ClapArgs;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const ENVD_READY_TIMEOUT: Duration = Duration::from_secs(30);
const ENVD_READY_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const ENVD_READY_PROBE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(ClapArgs)]
#[command(after_help = "Examples:
  aenv start my-template
  aenv start --cold docker.io/library/ubuntu:24.04
  aenv start --cold docker.io/library/ubuntu:24.04 --cpu 2 --mem 2048 --disk-size-mb 8192
  aenv start --cold -d docker.io/library/ubuntu:24.04
  aenv start my-template --image-mount /workspace=aenv/repo:main
  aenv start my-template --image-mount-ro /mnt/models=aenv/models:v1

Resource overrides are only supported with --cold.")]
pub struct Args {
    /// Template ID, snapshot alias, or external image reference when --cold is set
    #[arg(add = crate::commands::completion::add_start_target_candidates())]
    target: String,
    /// Start directly from an external OCI image instead of a template/snapshot
    #[arg(long)]
    cold: bool,
    /// Sandbox TTL in seconds
    #[arg(long, default_value_t = super::DEFAULT_TIMEOUT_SECS)]
    timeout: u32,
    #[command(flatten)]
    resources: super::CpuMemoryArgs,
    /// Root filesystem size in MiB for cold-start sandboxes (must be divisible by 1024)
    #[arg(long = "disk-size-mb", alias = "disk-mb", value_parser = parse_disk_size_mb)]
    disk_size_mb: Option<u32>,
    /// Start the sandbox and print its ID without attaching an interactive shell
    #[arg(short = 'd', long)]
    detach: bool,
    /// Mount a persistent volume using MOUNT_PATH=VOLUME_ID_OR_NAME (repeatable)
    #[arg(long = "volume", value_name = "MOUNT_PATH=VOLUME", action = clap::ArgAction::Append)]
    volumes: Vec<String>,
    /// Attach a managed drive by ID: DRIVE_ID[:ro|rw] (repeatable).
    /// Mounts read-only at /mnt/{DRIVE_ID} unless :rw is given; create
    /// drives with `aenv drive create`.
    #[arg(long = "drive-id", value_name = "DRIVE_ID[:ro|rw]", action = clap::ArgAction::Append)]
    drive_ids: Vec<String>,
    /// Attach a writable drive from an image using MOUNT_PATH=IMAGE (repeatable)
    #[arg(long = "image-mount", value_name = "MOUNT_PATH=IMAGE", action = clap::ArgAction::Append)]
    image_mounts: Vec<String>,
    /// Attach a read-only drive from an image using MOUNT_PATH=IMAGE (repeatable)
    #[arg(long = "image-mount-ro", value_name = "MOUNT_PATH=IMAGE", action = clap::ArgAction::Append)]
    read_only_image_mounts: Vec<String>,
}

fn parse_disk_size_mb(value: &str) -> std::result::Result<u32, String> {
    let size = value
        .parse::<u32>()
        .map_err(|_| "disk size must be a positive integer in MiB".to_string())?;
    if size == 0 || !size.is_multiple_of(1024) {
        return Err("disk size must be greater than 0 and divisible by 1024 MiB".to_string());
    }
    Ok(size)
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    let volume_mounts = parse_volume_mounts(&args.volumes)?;
    let mut attached_drives = parse_image_mounts(
        &args.image_mounts,
        &args.read_only_image_mounts,
        volume_mounts.as_ref(),
    )?;
    if let Some(managed) = parse_drive_ids(&args.drive_ids)? {
        attached_drives.get_or_insert_with(Vec::new).extend(managed);
    }
    let sandbox = if args.cold {
        client.create_cold_sandbox(
            &args.target,
            Some(args.timeout),
            args.resources.cpu_count,
            args.resources.memory_mb,
            args.disk_size_mb,
            volume_mounts,
            attached_drives,
        )?
    } else {
        if args.resources.is_set() || args.disk_size_mb.is_some() {
            anyhow::bail!("--cpu-count, --memory-mb, and --disk-size-mb require --cold");
        }
        client.create_sandbox(
            &args.target,
            Some(args.timeout),
            volume_mounts,
            attached_drives,
        )?
    };
    let sandbox_id = sandbox.sandbox_id;

    if args.detach {
        println!("{}", sandbox_id);
        return Ok(());
    }

    println!("Started sandbox {}", sandbox_id);
    let rt = super::tokio_rt()?;
    rt.block_on(wait_for_envd(
        &client,
        &sandbox_id,
        sandbox.envd_access_token.as_deref(),
    ))?;
    let code = rt.block_on(super::connect::attach(&client, &sandbox_id))?;
    std::process::exit(code);
}

pub(super) fn parse_volume_mounts(values: &[String]) -> Result<Option<HashMap<String, String>>> {
    if values.is_empty() {
        return Ok(None);
    }
    let mut mounts: HashMap<String, String> = HashMap::with_capacity(values.len());
    for value in values {
        let Some((mount_path, volume)) = value.split_once('=') else {
            anyhow::bail!("volume mount must use MOUNT_PATH=VOLUME syntax: {value}");
        };
        let mount_path = normalize_mount_path(mount_path)?;
        validate_volume_reference(volume)
            .with_context(|| format!("invalid volume reference in mount: {value}"))?;
        if mounts.contains_key(&mount_path) {
            anyhow::bail!("volume mount path is specified more than once: {mount_path}");
        }
        if mounts
            .keys()
            .any(|existing| mount_paths_overlap(existing, &mount_path))
        {
            anyhow::bail!("volume mount paths overlap: {mount_path}");
        }
        mounts.insert(mount_path, volume.to_owned());
    }
    Ok(Some(mounts))
}

/// Builds attached drives from writable and read-only MOUNT_PATH=IMAGE values.
/// Their paths must not overlap each other or a volume mount.
fn parse_image_mounts(
    writable: &[String],
    read_only: &[String],
    volume_mounts: Option<&HashMap<String, String>>,
) -> Result<Option<Vec<AttachedDrive>>> {
    if writable.is_empty() && read_only.is_empty() {
        return Ok(None);
    }
    let mut paths: Vec<String> = volume_mounts
        .map(|mounts| mounts.keys().cloned().collect())
        .unwrap_or_default();
    let mut drive_ids = HashSet::new();
    let mut drives = Vec::with_capacity(writable.len() + read_only.len());
    let values = writable
        .iter()
        .map(|value| (value, false))
        .chain(read_only.iter().map(|value| (value, true)));
    for (value, read_only) in values {
        let Some((mount_path, image)) = value
            .split_once('=')
            .filter(|(_, image)| !image.trim().is_empty())
        else {
            anyhow::bail!("image mount must use MOUNT_PATH=IMAGE syntax: {value}");
        };
        let mount_path = normalize_mount_path(mount_path)
            .with_context(|| format!("invalid image mount: {value}"))?;
        if paths
            .iter()
            .any(|existing| mount_paths_overlap(existing, &mount_path))
        {
            anyhow::bail!("image mount path overlaps another mount: {mount_path}");
        }
        paths.push(mount_path.clone());
        drives.push(AttachedDrive {
            drive_id: image_drive_id(&mount_path, &mut drive_ids),
            read_only: Some(read_only),
            mount_path: Some(mount_path),
            sub_path: None,
            disk_size_mb: None,
            source: AttachedDriveSource {
                image: Some(image.trim().to_owned()),
                drive_id: None,
            },
        });
    }
    Ok(Some(drives))
}

/// Derives a unique drive ID such as `image_mnt_models` from a normalized
/// mount path. The prefix keeps it clear of reserved drive IDs.
fn image_drive_id(mount_path: &str, used: &mut HashSet<String>) -> String {
    let base: String = format!("image{mount_path}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let mut drive_id = base.clone();
    let mut suffix = 2;
    while !used.insert(drive_id.clone()) {
        drive_id = format!("{base}_{suffix}");
        suffix += 1;
    }
    drive_id
}

fn normalize_mount_path(value: &str) -> Result<String> {
    if !value.starts_with('/') || value == "/" {
        anyhow::bail!("volume mount path must be an absolute guest path other than /: {value}");
    }
    if value.contains('\\')
        || value.chars().any(char::is_whitespace)
        || value.contains(',')
        || value.contains(':')
    {
        anyhow::bail!("volume mount path contains invalid characters or '..': {value}");
    }
    let mut normalized = String::new();
    for component in value.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            anyhow::bail!("volume mount path contains invalid characters or '..': {value}");
        }
        normalized.push('/');
        normalized.push_str(component);
    }
    if normalized.is_empty() {
        anyhow::bail!("volume mount path must be an absolute guest path other than /: {value}");
    }
    for reserved in [
        "/proc",
        "/sys",
        "/dev",
        "/run",
        "/agentenv",
        "/opt/agentenv",
    ] {
        if mount_paths_overlap(&normalized, reserved) {
            anyhow::bail!("volume mount path conflicts with reserved path: {value}");
        }
    }
    Ok(normalized)
}

fn mount_paths_overlap(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|suffix| suffix.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Parse `--drive-id DRIVE_ID[:ro|rw]` into managed attached-drive requests.
/// The drive ID is both the attachment identifier and the managed resource
/// reference. The guest mount path defaults to `/mnt/{DRIVE_ID}` and the
/// attachment is read-only unless `:rw` is given, matching the API default.
fn parse_drive_ids(values: &[String]) -> Result<Option<Vec<AttachedDrive>>> {
    if values.is_empty() {
        return Ok(None);
    }
    let mut drives = Vec::with_capacity(values.len());
    let mut seen = HashSet::with_capacity(values.len());
    for value in values {
        let (drive_id, read_only) = match value.split_once(':') {
            Some((drive_id, "ro")) => (drive_id, true),
            Some((drive_id, "rw")) => (drive_id, false),
            Some(_) => {
                anyhow::bail!("drive must use DRIVE_ID[:ro|rw] syntax: {value}");
            }
            None => (value.as_str(), true),
        };
        let drive_id = drive_id.trim();
        uuid::Uuid::parse_str(drive_id)
            .with_context(|| format!("drive ID must be a UUID: {value}"))?;
        if !seen.insert(drive_id.to_string()) {
            anyhow::bail!("drive ID is specified more than once: {drive_id}");
        }
        drives.push(AttachedDrive {
            drive_id: drive_id.to_string(),
            read_only: Some(read_only),
            mount_path: Some(format!("/mnt/{drive_id}")),
            sub_path: None,
            disk_size_mb: None,
            source: AttachedDriveSource {
                image: None,
                drive_id: Some(drive_id.to_string()),
            },
        });
    }
    Ok(Some(drives))
}

async fn wait_for_envd(
    client: &Client,
    sandbox_id: &str,
    envd_access_token: Option<&str>,
) -> Result<()> {
    let deadline = Instant::now() + ENVD_READY_TIMEOUT;
    while Instant::now() < deadline {
        if matches!(
            tokio::time::timeout(
                ENVD_READY_PROBE_TIMEOUT,
                client.transport(sandbox_id, envd_access_token)?.ready(),
            )
            .await
            .map(|result| result.is_ok()),
            Ok(true)
        ) {
            return Ok(());
        }
        tokio::time::sleep(ENVD_READY_PROBE_INTERVAL).await;
    }
    anyhow::bail!("sandbox {} envd not healthy within 30s", sandbox_id)
}

#[cfg(test)]
mod tests {
    use super::{parse_drive_ids, parse_image_mounts, parse_volume_mounts, Args};
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn secure_flag_is_not_accepted() {
        assert!(TestCli::try_parse_from(["test", "my-template"]).is_ok());
        assert!(TestCli::try_parse_from(["test", "--secure", "my-template"]).is_err());
    }

    #[test]
    fn parses_volume_mounts() {
        let values = vec![
            "/mnt/data=cache".to_owned(),
            "/opt/assets=assets".to_owned(),
        ];
        let mounts = parse_volume_mounts(&values).unwrap().unwrap();
        assert_eq!(mounts.get("/mnt/data"), Some(&"cache".to_owned()));
        assert_eq!(mounts.get("/opt/assets"), Some(&"assets".to_owned()));
    }

    #[test]
    fn rejects_invalid_or_duplicate_mounts() {
        assert!(parse_volume_mounts(&["data=cache".to_owned()]).is_err());
        assert!(parse_volume_mounts(&["/mnt/data".to_owned()]).is_err());
        assert!(
            parse_volume_mounts(&["/mnt/data=cache".to_owned(), "/mnt/data=other".to_owned()])
                .is_err()
        );
    }

    #[test]
    fn parses_managed_drive_ids() {
        let drives = parse_drive_ids(&[
            "00000000-0000-0000-0000-000000000001".to_owned(),
            "00000000-0000-0000-0000-000000000002:ro".to_owned(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].drive_id, "00000000-0000-0000-0000-000000000001");
        assert_eq!(drives[0].read_only, Some(true));
        assert_eq!(
            drives[0].mount_path.as_deref(),
            Some("/mnt/00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(
            drives[0].source.drive_id.as_deref(),
            Some("00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(drives[1].read_only, Some(true));
        assert!(drives[1].source.image.is_none());

        let read_write = parse_drive_ids(&["00000000-0000-0000-0000-000000000003:rw".to_owned()])
            .unwrap()
            .unwrap();
        assert_eq!(read_write[0].read_only, Some(false));
    }

    #[test]
    fn rejects_invalid_managed_drive_ids() {
        assert!(parse_drive_ids(&["not-a-uuid".to_owned()]).is_err());
        assert!(parse_drive_ids(&[
            "00000000-0000-0000-0000-000000000001".to_owned(),
            "00000000-0000-0000-0000-000000000001".to_owned(),
        ])
        .is_err());
        assert!(
            parse_drive_ids(&["00000000-0000-0000-0000-000000000001:write".to_owned()]).is_err()
        );
    }

    #[test]
    fn parses_image_mounts_as_attached_drives() {
        assert!(parse_image_mounts(&[], &[], None).unwrap().is_none());
        let drives = parse_image_mounts(
            &[
                "/workspace=registry.example.com:5000/repo:main".to_owned(),
                "/mnt/a-b=aenv/a".to_owned(),
            ],
            &[
                "/mnt/models/=aenv/models:v1".to_owned(),
                "/mnt/a.b=aenv/b".to_owned(),
            ],
            None,
        )
        .unwrap()
        .unwrap();
        let summary: Vec<_> = drives
            .iter()
            .map(|drive| {
                (
                    drive.drive_id.as_str(),
                    drive.mount_path.as_deref().unwrap(),
                    drive.source.image.as_deref().unwrap(),
                    drive.read_only.unwrap(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "image_workspace",
                    "/workspace",
                    "registry.example.com:5000/repo:main",
                    false
                ),
                ("image_mnt_a_b", "/mnt/a-b", "aenv/a", false),
                ("image_mnt_models", "/mnt/models", "aenv/models:v1", true),
                ("image_mnt_a_b_2", "/mnt/a.b", "aenv/b", true),
            ]
        );
    }

    #[test]
    fn image_mount_flags_parse_for_warm_and_cold_starts() {
        for cold in [false, true] {
            let mut values = vec!["test", "my-template"];
            if cold {
                values.push("--cold");
            }
            values.extend([
                "--image-mount",
                "/workspace=aenv/repo:main",
                "--image-mount-ro",
                "/mnt/models=aenv/models:v1",
            ]);
            let args = TestCli::try_parse_from(values).unwrap().args;
            let drives = parse_image_mounts(&args.image_mounts, &args.read_only_image_mounts, None)
                .unwrap()
                .unwrap();
            assert_eq!(drives.len(), 2);
            assert_eq!(drives[0].read_only, Some(false));
            assert_eq!(drives[1].read_only, Some(true));
        }
    }

    #[test]
    fn rejects_invalid_or_overlapping_image_mounts() {
        assert!(parse_image_mounts(&["/mnt/models".to_owned()], &[], None).is_err());
        assert!(parse_image_mounts(&["/mnt/models=".to_owned()], &[], None).is_err());
        assert!(parse_image_mounts(&["models=aenv/models".to_owned()], &[], None).is_err());
        assert!(parse_image_mounts(
            &["/mnt/models=aenv/a".to_owned()],
            &["/mnt/models/sub=aenv/b".to_owned()],
            None,
        )
        .is_err());
        let volumes = parse_volume_mounts(&["/mnt/data=cache".to_owned()]).unwrap();
        let overlapping = ["/mnt/data=aenv/models".to_owned()];
        assert!(parse_image_mounts(&overlapping, &[], volumes.as_ref()).is_err());
    }
}
