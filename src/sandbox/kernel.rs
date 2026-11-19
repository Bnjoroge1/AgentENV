//! Guest kernel identity: which kernel image a sandbox or template runs on.
//!
//! Firecracker restore does not read the configured kernel image: the guest
//! kernel lives in the memory snapshot. The node's default image is only booted
//! on a cold start and used for fresh template builds, so the identity recorded
//! here is metadata for listings. Nothing in this module gates a resume.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::cfg::AppConfig;
use crate::snapshot::SnapshotRuntimeVersions;

/// Kernel identity of the image a cold boot on this node would use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultKernel {
    /// Installed-kernel key, when the image is in the managed deps tree.
    pub deps_version: Option<String>,
    /// Kernel release from the image's `Linux version` banner: the string
    /// `uname -r` reports for a guest booted from this image.
    pub release: Option<String>,
    /// `sha256:<hex>` digest of the image file.
    pub image_digest: Option<String>,
}

impl DefaultKernel {
    /// Identity of the node's default kernel. The image is read once per path,
    /// size and mtime, so repeated calls cost a stat.
    pub fn resolve(config: &AppConfig) -> Self {
        let scan = cached_scan(&config.resolved_kernel_image_path());
        Self {
            deps_version: config.resolved_kernel_deps_version(),
            release: scan.as_ref().and_then(|scan| scan.release.clone()),
            image_digest: scan.map(|scan| scan.digest),
        }
    }
}

/// Whether a recorded kernel is the node's current default kernel. `None` when
/// the record and the default cannot be compared.
///
/// Installed-kernel keys decide when both sides have one. A matching key still
/// differs when both digests are known and disagree: a rebuilt image under the
/// same key is a different kernel. Without a shared key, the digests decide.
pub fn kernel_is_default(config: &AppConfig, recorded: &SnapshotRuntimeVersions) -> Option<bool> {
    let recorded_key = non_empty(recorded.kernel_deps_version.as_deref());
    let recorded_digest = non_empty(recorded.kernel_image_digest.as_deref());
    let path = config.resolved_kernel_image_path();
    let current_key = config.resolved_kernel_deps_version();
    if let (Some(recorded_key), Some(current_key)) = (recorded_key, current_key.as_deref()) {
        if recorded_key != current_key {
            return Some(false);
        }
        return Some(match (recorded_digest, cached_digest(&path)) {
            (Some(recorded), Some(current)) => recorded == current,
            _ => true,
        });
    }
    let recorded = recorded_digest?;
    Some(recorded == cached_digest(&path)?)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The facts read from one kernel image.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ImageScan {
    digest: String,
    release: Option<String>,
}

#[derive(Clone)]
struct CachedScan {
    len: u64,
    modified: SystemTime,
    scan: ImageScan,
}

static SCANS: LazyLock<Mutex<HashMap<PathBuf, CachedScan>>> = LazyLock::new(Mutex::default);

fn lock_scans() -> MutexGuard<'static, HashMap<PathBuf, CachedScan>> {
    SCANS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cached_digest(path: &Path) -> Option<String> {
    cached_scan(path).map(|scan| scan.digest)
}

fn cached_scan(path: &Path) -> Option<ImageScan> {
    let metadata = fs::metadata(path).ok()?;
    let len = metadata.len();
    // Without an mtime the cache cannot tell whether the file changed.
    let Ok(modified) = metadata.modified() else {
        return scan_image(path).ok();
    };
    if let Some(cached) = lock_scans()
        .get(path)
        .filter(|cached| cached.len == len && cached.modified == modified)
    {
        return Some(cached.scan.clone());
    }
    let scan = scan_image(path).ok()?;
    lock_scans().insert(
        path.to_path_buf(),
        CachedScan {
            len,
            modified,
            scan: scan.clone(),
        },
    );
    Some(scan)
}

/// The kernel prints this before its release string at boot.
const BANNER: &[u8] = b"Linux version ";
/// Longest release string the kernel allows (`__NEW_UTS_LEN`).
const RELEASE_MAX_LEN: usize = 64;
const READ_CHUNK_BYTES: usize = 1 << 20;

fn scan_image(path: &Path) -> io::Result<ImageScan> {
    let digest = sha256_file(path)?;
    let release = find_release(&mut File::open(path)?, READ_CHUNK_BYTES)?;
    Ok(ImageScan {
        digest: format!("sha256:{digest}"),
        release,
    })
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    loop {
        let filled = read_full(&mut file, &mut chunk)?;
        hasher.update(&chunk[..filled]);
        if filled < chunk.len() {
            break;
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Finds the release after the first `Linux version` banner that is followed by
/// a plausible release string. Windows overlap by the banner length, so a
/// banner split between two windows is still found.
fn find_release(file: &mut File, window_bytes: usize) -> io::Result<Option<String>> {
    debug_assert!(window_bytes > BANNER.len());
    let mut window = vec![0u8; window_bytes];
    let mut start = 0u64;
    loop {
        file.seek(SeekFrom::Start(start))?;
        let filled = read_full(file, &mut window)?;
        for at in banner_offsets(&window[..filled]) {
            let release_at = start + (at + BANNER.len()) as u64;
            if let Some(release) = release_starting_at(file, release_at)? {
                return Ok(Some(release));
            }
        }
        if filled < window.len() {
            return Ok(None);
        }
        start += (filled - (BANNER.len() - 1)) as u64;
    }
}

fn banner_offsets(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    bytes
        .windows(BANNER.len())
        .enumerate()
        .filter(|(_, window)| *window == BANNER)
        .map(|(at, _)| at)
}

/// The release string starting at `at`, when it looks like one.
fn release_starting_at(file: &mut File, at: u64) -> io::Result<Option<String>> {
    file.seek(SeekFrom::Start(at))?;
    let mut buf = [0u8; RELEASE_MAX_LEN + 1];
    let filled = read_full(file, &mut buf)?;
    let token_len = buf[..filled]
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(filled);
    let token = &buf[..token_len];
    let plausible = token_len <= RELEASE_MAX_LEN
        && token.first().is_some_and(u8::is_ascii_digit)
        && token
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'));
    Ok(plausible.then(|| String::from_utf8_lossy(token).into_owned()))
}

/// Fills `buf` from `file`, stopping early only at end of file.
fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const KEY: &str = "6.18.0-preloop3";

    fn managed_config(deps: &Path) -> AppConfig {
        let mut config = AppConfig {
            deps_path: deps.to_path_buf(),
            ..AppConfig::default()
        };
        config.kernel.version = Some(KEY.to_string());
        config
    }

    /// A stand-in kernel image: zero padding, then the banner, so the release
    /// sits past the first read window.
    fn image_bytes(release: &str) -> Vec<u8> {
        let mut bytes = vec![0u8; 3000];
        bytes.extend_from_slice(
            format!("Linux version {release} (builder@host) (gcc) #1 SMP\n").as_bytes(),
        );
        bytes.extend_from_slice(&[0xAA; 100]);
        bytes
    }

    fn sha256_of(bytes: &[u8]) -> String {
        format!("sha256:{:x}", Sha256::digest(bytes))
    }

    fn write_default_image(config: &AppConfig, bytes: &[u8]) -> PathBuf {
        let path = config.resolved_kernel_image_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn record(key: Option<&str>, digest: Option<&str>) -> SnapshotRuntimeVersions {
        SnapshotRuntimeVersions::new(
            "6.18.0-preloop3".to_string(),
            "1.16.1".to_string(),
            "envd".to_string(),
            "0.1.0".to_string(),
        )
        .with_kernel_identity(key.map(str::to_string), digest.map(str::to_string))
    }

    #[test]
    fn resolve_reads_key_release_and_digest_from_the_image() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());
        let bytes = image_bytes(KEY);
        write_default_image(&config, &bytes);

        let kernel = DefaultKernel::resolve(&config);

        assert_eq!(kernel.deps_version.as_deref(), Some(KEY));
        assert_eq!(kernel.release.as_deref(), Some(KEY));
        assert_eq!(kernel.image_digest, Some(sha256_of(&bytes)));
    }

    #[test]
    fn resolve_without_an_image_records_no_digest_or_release() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());

        let kernel = DefaultKernel::resolve(&config);

        assert_eq!(kernel.deps_version.as_deref(), Some(KEY));
        assert_eq!(kernel.release, None);
        assert_eq!(kernel.image_digest, None);
    }

    #[test]
    fn kernel_is_default_compares_installed_kernel_keys() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());

        assert_eq!(
            kernel_is_default(&config, &record(Some(KEY), None)),
            Some(true)
        );
        assert_eq!(
            kernel_is_default(&config, &record(Some("6.1.175"), None)),
            Some(false)
        );
        assert_eq!(kernel_is_default(&config, &record(None, None)), None);
        assert_eq!(
            kernel_is_default(&config, &record(Some(" "), Some(""))),
            None
        );
    }

    #[test]
    fn kernel_is_default_treats_a_rebuilt_image_under_the_same_key_as_stale() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());
        let current = image_bytes(KEY);
        write_default_image(&config, &current);

        assert_eq!(
            kernel_is_default(&config, &record(Some(KEY), Some(&sha256_of(&current)))),
            Some(true)
        );
        assert_eq!(
            kernel_is_default(
                &config,
                &record(Some(KEY), Some(&sha256_of(b"older build")))
            ),
            Some(false)
        );
    }

    #[test]
    fn kernel_is_default_compares_digests_for_an_explicit_image_path() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = AppConfig {
            deps_path: temp.path().to_path_buf(),
            ..AppConfig::default()
        };
        let explicit = temp.path().join("custom/vmlinux.bin");
        fs::create_dir_all(explicit.parent().unwrap()).unwrap();
        let current = image_bytes("6.18.0-custom");
        fs::write(&explicit, &current).unwrap();
        config.kernel.image_path = Some(explicit);

        assert_eq!(
            kernel_is_default(&config, &record(None, Some(&sha256_of(&current)))),
            Some(true)
        );
        assert_eq!(
            kernel_is_default(&config, &record(None, Some(&sha256_of(b"other")))),
            Some(false)
        );
        // A key alone cannot be compared with an explicit image.
        assert_eq!(kernel_is_default(&config, &record(Some(KEY), None)), None);
    }

    #[test]
    fn kernel_is_default_is_unknown_when_the_default_image_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());

        assert_eq!(
            kernel_is_default(&config, &record(None, Some(&sha256_of(b"kernel")))),
            None
        );
    }

    #[test]
    fn cache_rescans_when_the_image_changes() {
        let temp = tempfile::tempdir().unwrap();
        let config = managed_config(temp.path());
        let first = image_bytes(KEY);
        let path = write_default_image(&config, &first);
        assert_eq!(
            DefaultKernel::resolve(&config).image_digest,
            Some(sha256_of(&first))
        );

        // A different length, so the cache key changes regardless of mtime resolution.
        let second = image_bytes("6.18.0-preloop4-rebuilt");
        fs::File::create(&path).unwrap().write_all(&second).unwrap();

        let kernel = DefaultKernel::resolve(&config);
        assert_eq!(kernel.image_digest, Some(sha256_of(&second)));
        assert_eq!(kernel.release.as_deref(), Some("6.18.0-preloop4-rebuilt"));
    }

    #[test]
    fn find_release_finds_a_banner_split_across_windows() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vmlinux.bin");
        let mut bytes = vec![0u8; 10];
        bytes.extend_from_slice(format!("Linux version {KEY} (x)").as_bytes());
        bytes.extend_from_slice(&[0u8; 20]);
        fs::write(&path, &bytes).unwrap();

        // With 16-byte windows the banner starts at offset 10 and straddles the
        // first window's end; only a later, overlapping window holds all of it.
        let release = find_release(&mut File::open(&path).unwrap(), 16).unwrap();

        assert_eq!(release.as_deref(), Some(KEY));
    }

    #[test]
    fn find_release_skips_banners_without_a_plausible_release() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vmlinux.bin");
        let mut bytes = b"Linux version %s (format string)\0".to_vec();
        bytes.extend_from_slice(b"Linux version ");
        bytes.push(b'6');
        bytes.extend_from_slice(&[b'a'; RELEASE_MAX_LEN]);
        bytes.extend_from_slice(b" (too long)\0");
        bytes.extend_from_slice(format!("Linux version {KEY} (real)").as_bytes());
        fs::write(&path, &bytes).unwrap();

        let release = find_release(&mut File::open(&path).unwrap(), READ_CHUNK_BYTES).unwrap();

        assert_eq!(release.as_deref(), Some(KEY));
    }

    #[test]
    fn find_release_is_none_without_a_banner() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vmlinux.bin");
        fs::write(&path, b"no banner in this image").unwrap();

        let release = find_release(&mut File::open(&path).unwrap(), READ_CHUNK_BYTES).unwrap();

        assert_eq!(release, None);
    }
}
