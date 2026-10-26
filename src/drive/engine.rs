//! Host-side dm-thin and LUKS2 primitives.
//!
//! Commands are executed directly (never through a shell) with fixed argv
//! entries derived from a canonical UUID or a validated numeric thin id.
//! LUKS passphrases are written to the child's stdin, never argv, files, or
//! logs. All failures are reported as `DriveError::Backend`; nothing falls
//! back to sparse files or plaintext when a tool or capability is unavailable.

use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::DriveError;
use super::DriveFilesystem;

pub(crate) const LUKS_KEY_SIZE_BITS: u32 = 512;
/// Reserved numeric id for the engine-owned allocation ledger inside the pool.
pub(crate) const LEDGER_THIN_ID: u32 = (1 << 24) - 1;
const LEDGER_NAME: &str = "aenv-drive-ledger";
const LEDGER_SECTORS: u64 = 8;
const LEDGER_BYTES: usize = 4096;
const LEDGER_HEADER_BYTES: usize = 26;
const LEDGER_CHECKSUM_BYTES: usize = 32;
const LEDGER_CHECKSUM_OFFSET: usize = LEDGER_BYTES - LEDGER_CHECKSUM_BYTES;
const LEDGER_MAGIC: &[u8; 16] = b"AENVDRIVELEDGR01";
const LEDGER_VERSION: u32 = 2;
const MAX_STDERR_CHARS: usize = 512;
/// Conservative default deadline for host-side commands: dmsetup queries,
/// cryptsetup open/close/uuid probes, and ledger reads/writes. All are
/// metadata-only operations expected to complete in well under a second.
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// `cryptsetup luksFormat` runs an Argon2id key derivation and writes a new
/// LUKS2 header; give it more room than metadata-only operations.
const LUKS_FORMAT_TIMEOUT: Duration = Duration::from_secs(300);
/// `mkfs.ext4` scales with volume size; allow headroom for large managed
/// drives instead of the metadata-only default.
const MKFS_TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(Clone, Debug)]
pub(crate) struct PoolUsage {
    pub data_used_blocks: u64,
    pub data_total_blocks: u64,
    pub data_block_size_bytes: u64,
    pub metadata_used_blocks: u64,
    pub metadata_total_blocks: u64,
    pub needs_check: bool,
}

pub(crate) trait DriveEngine: Send + Sync {
    fn pool_usage(&self) -> Result<PoolUsage, DriveError>;
    /// Allocate a new logical thin volume in the pool.
    ///
    /// A successful call proves that `dev_id` was newly created. Existing
    /// logical volumes are never treated as an idempotent success.
    fn allocate_thin_volume(&self, dev_id: u32) -> Result<(), DriveError>;
    /// Create a named dm-thin mapping for an already allocated logical volume.
    fn create_thin(&self, name: &str, dev_id: u32, sectors: u64) -> Result<(), DriveError>;
    fn remove_thin(&self, name: &str) -> Result<(), DriveError>;
    fn delete_thin_volume(&self, dev_id: u32) -> Result<(), DriveError>;
    fn thin_exists(&self, name: &str) -> Result<bool, DriveError>;
    /// Check whether a logical thin volume exists without allocating or deleting it.
    fn thin_volume_exists(&self, dev_id: u32) -> Result<bool, DriveError>;
    fn mapper_exists(&self, name: &str) -> Result<bool, DriveError>;
    fn format_luks(&self, device: &Path, key: &[u8], drive_id: &str) -> Result<(), DriveError>;
    fn open_luks(
        &self,
        device: &Path,
        mapper: &str,
        key: &[u8],
        read_only: bool,
    ) -> Result<(), DriveError>;
    /// LUKS2 header UUID, or `None` when the device is not a LUKS container.
    fn luks_uuid(&self, device: &Path) -> Result<Option<String>, DriveError>;
    fn close_luks(&self, mapper: &str) -> Result<(), DriveError>;
    fn make_filesystem(&self, device: &Path, filesystem: DriveFilesystem)
        -> Result<(), DriveError>;
    fn thin_path(&self, name: &str) -> PathBuf;
    fn mapper_path(&self, name: &str) -> PathBuf;
    /// Stable identity of the configured dm pool (name plus its non-empty device UUID).
    ///
    /// Implementations must fail closed when the device-mapper UUID is absent or malformed.
    fn pool_binding(&self) -> Result<String, DriveError>;
    /// Read the engine-owned ledger; `None` means uninitialized/missing.
    /// Reads may map an existing reserved logical volume but never allocate one.
    fn read_ledger(&self, binding: &str) -> Result<Option<u32>, DriveError>;
    /// Initialize a fresh ledger; allocates the reserved logical volume only when
    /// it is not already mapped and fails if the pool carries a collision.
    fn initialize_ledger(&self, binding: &str) -> Result<(), DriveError>;
    /// Advance the durable high-water mark; never moves it backwards.
    fn write_ledger(&self, binding: &str, last_allocated: u32) -> Result<(), DriveError>;
}

pub(crate) struct DmCryptEngine {
    pool: String,
    /// `major:minor` of the configured pool.
    ///
    /// Device-mapper resolves device paths in a table in the *host* mount
    /// namespace, so `thin <pool-name> <id>` fails whenever the engine runs in
    /// a container whose `/dev/mapper` is private. Addressing the pool by its
    /// device number is namespace-independent and works identically on a host.
    pool_device: std::sync::OnceLock<String>,
    dmsetup: PathBuf,
    cryptsetup: PathBuf,
    mkfs_ext4: PathBuf,
    /// `--iter-time` for new headers; `None` keeps cryptsetup's default.
    luks_iter_time_ms: Option<u64>,
}

impl DmCryptEngine {
    pub(crate) fn new(pool: String, luks_iter_time_ms: Option<u64>) -> Result<Self, DriveError> {
        validate_dm_name(&pool)?;
        Ok(Self {
            pool,
            pool_device: std::sync::OnceLock::new(),
            dmsetup: resolve_binary("dmsetup", "lvm2/dmsetup")?,
            cryptsetup: resolve_binary("cryptsetup", "cryptsetup")?,
            mkfs_ext4: resolve_binary("mkfs.ext4", "e2fsprogs")?,
            luks_iter_time_ms,
        })
    }

    fn dm(&self) -> &Path {
        &self.dmsetup
    }

    /// Resolve the pool to `major:minor` once and reuse it in thin tables.
    fn pool_device(&self) -> Result<&str, DriveError> {
        if let Some(device) = self.pool_device.get() {
            return Ok(device.as_str());
        }
        let output = run_checked(
            self.dm(),
            &[
                "info".to_owned(),
                "-c".to_owned(),
                "--noheadings".to_owned(),
                "-o".to_owned(),
                "major,minor".to_owned(),
                self.pool.clone(),
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        let device = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let (major, minor) = device.split_once(':').ok_or_else(|| {
            DriveError::Backend("managed drive pool has no device number".to_owned())
        })?;
        if major.parse::<u32>().is_err() || minor.parse::<u32>().is_err() {
            return Err(DriveError::Backend(
                "managed drive pool device number is invalid".to_owned(),
            ));
        }
        let _ = self.pool_device.set(device);
        Ok(self.pool_device.get().expect("pool device just set"))
    }

    /// Make sure `/dev/mapper/<name>` exists.
    ///
    /// Device-mapper normally relies on udev to create the node, and the
    /// engine deliberately runs its helpers with a cleared environment (so a
    /// service-level `DM_DISABLE_UDEV` never applies). Creating the node from
    /// the device number keeps the engine working on hosts with udev, hosts
    /// without it, and in containers whose `/dev` is private.
    fn ensure_mapper_node(&self, name: &str) -> Result<(), DriveError> {
        let path = self.thin_path(name);
        if path.exists() {
            return Ok(());
        }
        let output = run_checked(
            self.dm(),
            &[
                "info".to_owned(),
                "-c".to_owned(),
                "--noheadings".to_owned(),
                "-o".to_owned(),
                "major,minor".to_owned(),
                name.to_owned(),
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        let device = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let (major, minor) = device
            .split_once(':')
            .ok_or_else(|| DriveError::Backend("mapped device has no device number".to_owned()))?;
        let major: u64 = major
            .parse()
            .map_err(|_| DriveError::Backend("mapped device major is invalid".to_owned()))?;
        let minor: u64 = minor
            .parse()
            .map_err(|_| DriveError::Backend("mapped device minor is invalid".to_owned()))?;
        use nix::sys::stat::{makedev, mknod, Mode, SFlag};
        mknod(
            &path,
            SFlag::S_IFBLK,
            Mode::from_bits_truncate(0o600),
            makedev(major, minor),
        )
        .map_err(|error| {
            DriveError::Backend(format!("create device node {}: {error}", path.display()))
        })?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        Ok(())
    }

    fn crypt(&self) -> &Path {
        &self.cryptsetup
    }
}

impl DriveEngine for DmCryptEngine {
    fn pool_usage(&self) -> Result<PoolUsage, DriveError> {
        let table = run_checked(
            self.dm(),
            &["table".to_owned(), self.pool.clone()],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        let status = run_checked(
            self.dm(),
            &["status".to_owned(), self.pool.clone()],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        let table = String::from_utf8_lossy(&table.stdout);
        let status = String::from_utf8_lossy(&status.stdout);
        let data_block_size_sectors = parse_pool_table(&table)?;
        let (metadata_used, metadata_total, data_used, data_total, needs_check) =
            parse_pool_status(&status)?;
        Ok(PoolUsage {
            data_used_blocks: data_used,
            data_total_blocks: data_total,
            data_block_size_bytes: data_block_size_sectors
                .checked_mul(512)
                .filter(|bytes| *bytes > 0)
                .ok_or_else(|| {
                    DriveError::Backend("dm-thin data block size is invalid".to_owned())
                })?,
            metadata_used_blocks: metadata_used,
            metadata_total_blocks: metadata_total,
            needs_check,
        })
    }

    fn allocate_thin_volume(&self, dev_id: u32) -> Result<(), DriveError> {
        if dev_id == 0 {
            return Err(DriveError::Backend(
                "cannot allocate thin device id 0".to_owned(),
            ));
        }
        let message = format!("create_thin {dev_id}");
        let output = run_output(
            self.dm(),
            &[
                "message".to_owned(),
                self.pool.clone(),
                "0".to_owned(),
                message,
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = stderr_text(&output);
        Err(command_failure(
            "dmsetup message create_thin",
            &stderr,
            output.status.code(),
        ))
    }

    fn create_thin(&self, name: &str, dev_id: u32, sectors: u64) -> Result<(), DriveError> {
        validate_dm_name(name)?;
        if sectors == 0 {
            return Err(DriveError::Backend(
                "cannot create a zero-length thin device".to_owned(),
            ));
        }
        let table = format!("0 {sectors} thin {} {dev_id}", self.pool_device()?);
        run_checked(
            self.dm(),
            &[
                "create".to_owned(),
                name.to_owned(),
                "--table".to_owned(),
                table,
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        self.ensure_mapper_node(name)
    }

    fn remove_thin(&self, name: &str) -> Result<(), DriveError> {
        validate_dm_name(name)?;
        if !self.thin_exists(name)? {
            return Ok(());
        }
        // The device can still be held open for a moment after its consumer
        // (the Firecracker process, or udev probing the mapping being removed)
        // goes away, and a bare `dmsetup remove` then fails with EBUSY. `--retry`
        // waits for the holder to drain instead of turning that into a 500.
        run_checked(
            self.dm(),
            &["remove".to_owned(), "--retry".to_owned(), name.to_owned()],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        Ok(())
    }

    fn delete_thin_volume(&self, dev_id: u32) -> Result<(), DriveError> {
        if dev_id == 0 {
            return Err(DriveError::Backend(
                "cannot delete thin device id 0".to_owned(),
            ));
        }
        if dev_id == LEDGER_THIN_ID {
            return Err(DriveError::Backend(
                "cannot delete the engine ledger thin device".to_owned(),
            ));
        }
        let message = format!("delete {dev_id}");
        let output = run_output(
            self.dm(),
            &[
                "message".to_owned(),
                self.pool.clone(),
                "0".to_owned(),
                message,
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = stderr_text(&output);
        if is_missing_error(&stderr) {
            // The volume is already gone; deletion is idempotent.
            return Ok(());
        }
        Err(command_failure(
            "dmsetup message",
            &stderr,
            output.status.code(),
        ))
    }

    fn thin_exists(&self, name: &str) -> Result<bool, DriveError> {
        validate_dm_name(name)?;
        device_exists(self.dm(), name)
    }

    fn thin_volume_exists(&self, dev_id: u32) -> Result<bool, DriveError> {
        if dev_id == 0 || dev_id >= LEDGER_THIN_ID {
            return Err(DriveError::Backend(
                "invalid managed drive thin device id".to_owned(),
            ));
        }
        let name = format!("aenv-drive-probe-{dev_id}");
        if device_exists(self.dm(), &name)? {
            return Err(DriveError::Backend(
                "thin-volume probe mapping already exists".to_owned(),
            ));
        }
        let table = format!("0 {LEDGER_SECTORS} thin {} {dev_id}", self.pool_device()?);
        let output = run_output(
            self.dm(),
            &[
                "create".to_owned(),
                name.clone(),
                "--table".to_owned(),
                table,
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            run_checked(
                self.dm(),
                &["remove".to_owned(), name],
                None,
                DEFAULT_COMMAND_TIMEOUT,
            )?;
            return Ok(true);
        }
        let stderr = stderr_text(&output);
        if is_missing_thin_error(&stderr) {
            return Ok(false);
        }
        Err(command_failure(
            "dmsetup create thin-volume probe",
            &stderr,
            output.status.code(),
        ))
    }

    fn mapper_exists(&self, name: &str) -> Result<bool, DriveError> {
        validate_dm_name(name)?;
        device_exists(self.dm(), name)
    }

    fn format_luks(&self, device: &Path, key: &[u8], drive_id: &str) -> Result<(), DriveError> {
        validate_key_length(key)?;
        validate_device_path(device)?;
        super::state::canonical_uuid(drive_id)?;
        let device = path_text(device)?;
        let args = luks_format_args(&device, key.len(), drive_id, self.luks_iter_time_ms);
        run_checked(self.crypt(), &args, Some(key), LUKS_FORMAT_TIMEOUT)?;
        Ok(())
    }

    fn open_luks(
        &self,
        device: &Path,
        mapper: &str,
        key: &[u8],
        read_only: bool,
    ) -> Result<(), DriveError> {
        validate_key_length(key)?;
        validate_device_path(device)?;
        validate_dm_name(mapper)?;
        let device = path_text(device)?;
        let mut args = vec![
            "luksOpen".to_owned(),
            "--key-file".to_owned(),
            "-".to_owned(),
            "--keyfile-size".to_owned(),
            key.len().to_string(),
        ];
        if read_only {
            args.push("--readonly".to_owned());
        }
        args.push(device);
        args.push(mapper.to_owned());
        run_checked(self.crypt(), &args, Some(key), DEFAULT_COMMAND_TIMEOUT)?;
        self.ensure_mapper_node(mapper)
    }

    fn luks_uuid(&self, device: &Path) -> Result<Option<String>, DriveError> {
        validate_device_path(device)?;
        // The node may be missing even though the mapping exists: libdevmapper
        // only creates `/dev/mapper/<name>` with udev, and this engine clears
        // its child environment. Recreate it from the device number before
        // asking cryptsetup, otherwise an existing mapping looks absent.
        if let Some(name) = device.file_name().and_then(|name| name.to_str()) {
            if let Ok(true) = device_exists(self.dm(), name) {
                self.ensure_mapper_node(name)?;
            }
        }
        let device = path_text(device)?;
        let output = run_output(
            self.crypt(),
            &["luksUUID".to_owned(), device],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            let uuid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            return Ok((!uuid.is_empty()).then_some(uuid));
        }
        let stderr = stderr_text(&output);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("not a valid luks") || lower.contains("not a luks") {
            return Ok(None);
        }
        Err(command_failure(
            "cryptsetup luksUUID",
            &stderr,
            output.status.code(),
        ))
    }

    fn close_luks(&self, mapper: &str) -> Result<(), DriveError> {
        validate_dm_name(mapper)?;
        if !device_exists(self.dm(), mapper)? {
            return Ok(());
        }
        let output = run_output(
            self.crypt(),
            &["close".to_owned(), mapper.to_owned()],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = stderr_text(&output);
        if is_missing_error(&stderr) {
            return Ok(());
        }
        Err(command_failure(
            "cryptsetup close",
            &stderr,
            output.status.code(),
        ))
    }

    fn make_filesystem(
        &self,
        device: &Path,
        filesystem: DriveFilesystem,
    ) -> Result<(), DriveError> {
        match filesystem {
            DriveFilesystem::None => Ok(()),
            DriveFilesystem::Ext4 => {
                validate_device_path(device)?;
                let device = path_text(device)?;
                run_checked(
                    &self.mkfs_ext4,
                    &["-q".to_owned(), "-F".to_owned(), device],
                    None,
                    MKFS_TIMEOUT,
                )?;
                Ok(())
            }
        }
    }

    fn thin_path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/dev/mapper/{name}"))
    }

    fn mapper_path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/dev/mapper/{name}"))
    }

    fn pool_binding(&self) -> Result<String, DriveError> {
        let output = run_checked(
            self.dm(),
            &[
                "info".to_owned(),
                "--noheadings".to_owned(),
                "--columns".to_owned(),
                "-o".to_owned(),
                "uuid".to_owned(),
                self.pool.clone(),
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        let uuid = parse_dm_uuid(&output.stdout)?;
        Ok(format!("name:{}\nuuid:{uuid}", self.pool))
    }

    fn read_ledger(&self, binding: &str) -> Result<Option<u32>, DriveError> {
        let mapping = self.ensure_ledger_mapping(false)?;
        if matches!(mapping, LedgerMapping::Missing) {
            return Ok(None);
        }
        let bytes = self.read_ledger_bytes()?;
        let parsed = parse_ledger(&bytes, binding);
        if matches!(mapping, LedgerMapping::ExistingLogicalMapped)
            && !matches!(&parsed, Ok(Some(_)))
        {
            self.remove_thin(LEDGER_NAME)?;
        }
        parsed
    }

    fn initialize_ledger(&self, binding: &str) -> Result<(), DriveError> {
        let mapping = self.ensure_ledger_mapping(true)?;
        let bytes = self.read_ledger_bytes()?;
        match parse_ledger(&bytes, binding)? {
            Some(_) => Ok(()),
            None if matches!(mapping, LedgerMapping::NewlyAllocated) => {
                self.write_ledger_bytes(binding, 0)
            }
            None => Err(DriveError::Backend(
                "managed drive ledger is uninitialized; refusing to overwrite an existing logical volume"
                    .to_owned(),
            )),
        }
    }

    fn write_ledger(&self, binding: &str, last_allocated: u32) -> Result<(), DriveError> {
        if last_allocated >= LEDGER_THIN_ID {
            return Err(DriveError::Backend(
                "drive thin id collides with the engine ledger".to_owned(),
            ));
        }
        let mapping = self.ensure_ledger_mapping(false)?;
        if matches!(mapping, LedgerMapping::Missing) {
            return Err(DriveError::Backend(
                "managed drive ledger is missing".to_owned(),
            ));
        }
        let bytes = self.read_ledger_bytes()?;
        let current = parse_ledger(&bytes, binding)?.ok_or_else(|| {
            DriveError::Backend("managed drive ledger is not initialized".to_owned())
        })?;
        if last_allocated <= current {
            return Ok(());
        }
        self.write_ledger_bytes(binding, last_allocated)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LedgerMapping {
    Missing,
    Existing,
    ExistingLogicalMapped,
    NewlyAllocated,
}

impl DmCryptEngine {
    /// Ensure the reserved logical ledger volume is mapped.
    ///
    /// Reads may only map an already allocated logical volume. Fresh
    /// initialization is the sole path allowed to allocate the reserved id.
    fn ensure_ledger_mapping(
        &self,
        allocate_if_missing: bool,
    ) -> Result<LedgerMapping, DriveError> {
        if device_exists(self.dm(), LEDGER_NAME)? {
            let output = run_checked(
                self.dm(),
                &["table".to_owned(), LEDGER_NAME.to_owned()],
                None,
                DEFAULT_COMMAND_TIMEOUT,
            )?;
            let table = String::from_utf8_lossy(&output.stdout);
            // The table may address the pool by name (older maps) or by device
            // number (what this engine writes); accept either binding.
            if !ledger_table_matches(&table, &self.pool)
                && !ledger_table_matches(&table, self.pool_device()?)
            {
                return Err(DriveError::Backend(
                    "existing drive ledger mapping does not belong to the configured pool"
                        .to_owned(),
                ));
            }
            return Ok(LedgerMapping::Existing);
        }

        let table = format!(
            "0 {LEDGER_SECTORS} thin {} {LEDGER_THIN_ID}",
            self.pool_device()?
        );
        if allocate_if_missing {
            self.allocate_thin_volume(LEDGER_THIN_ID)?;
        }
        let output = run_output(
            self.dm(),
            &[
                "create".to_owned(),
                LEDGER_NAME.to_owned(),
                "--table".to_owned(),
                table,
            ],
            None,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        if output.status.success() {
            self.ensure_mapper_node(LEDGER_NAME)?;
            return Ok(if allocate_if_missing {
                LedgerMapping::NewlyAllocated
            } else {
                LedgerMapping::ExistingLogicalMapped
            });
        }
        if !allocate_if_missing && is_missing_thin_error(&stderr_text(&output)) {
            return Ok(LedgerMapping::Missing);
        }
        // A pool that has never been used has no ledger volume, so the
        // map-only attempt fails inside the thin target: depending on the
        // kernel/libdevmapper version that is ENOENT or ENODATA. Both mean
        // "this thin id is not allocated", which is exactly `Missing`; a
        // genuinely unusable pool fails again on the allocating path.
        if !allocate_if_missing {
            let stderr = stderr_text(&output);
            if stderr.contains("No such file or directory") || stderr.contains("No data available")
            {
                return Ok(LedgerMapping::Missing);
            }
        }
        let stderr = stderr_text(&output);
        Err(command_failure(
            "dmsetup create ledger mapping",
            &stderr,
            output.status.code(),
        ))
    }

    fn open_ledger_file(&self, write: bool) -> Result<std::fs::File, DriveError> {
        let path = self.thin_path(LEDGER_NAME);
        let mut last_error = None;
        for _ in 0..40 {
            let attempt = if write {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
            } else {
                std::fs::File::open(&path)
            };
            match attempt {
                Ok(file) => return Ok(file),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    last_error = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(error) => {
                    return Err(DriveError::Backend(format!(
                        "open managed drive ledger: {error}"
                    )));
                }
            }
        }
        Err(DriveError::Backend(format!(
            "open managed drive ledger: {}",
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "device node did not appear".to_owned())
        )))
    }

    fn read_ledger_bytes(&self) -> Result<Vec<u8>, DriveError> {
        let mut file = self.open_ledger_file(false)?;
        let mut bytes = vec![0_u8; LEDGER_BYTES];
        file.read_exact(&mut bytes)
            .map_err(|error| DriveError::Backend(format!("read managed drive ledger: {error}")))?;
        Ok(bytes)
    }

    fn write_ledger_bytes(&self, binding: &str, last_allocated: u32) -> Result<(), DriveError> {
        let mut record = vec![0_u8; LEDGER_BYTES];
        record[..LEDGER_MAGIC.len()].copy_from_slice(LEDGER_MAGIC);
        record[16..20].copy_from_slice(&LEDGER_VERSION.to_le_bytes());
        record[20..24].copy_from_slice(&last_allocated.to_le_bytes());
        let binding = binding.as_bytes();
        let binding_len = u16::try_from(binding.len()).map_err(|_| {
            DriveError::Backend("managed drive pool binding is too long".to_owned())
        })?;
        if LEDGER_HEADER_BYTES + binding.len() > LEDGER_CHECKSUM_OFFSET {
            return Err(DriveError::Backend(
                "managed drive pool binding is too long".to_owned(),
            ));
        }
        record[24..26].copy_from_slice(&binding_len.to_le_bytes());
        record[26..26 + binding.len()].copy_from_slice(binding);
        let checksum = ledger_checksum(&record[..LEDGER_CHECKSUM_OFFSET]);
        record[LEDGER_CHECKSUM_OFFSET..].copy_from_slice(&checksum);

        let mut file = self.open_ledger_file(true)?;
        file.seek(SeekFrom::Start(0))
            .map_err(|error| DriveError::Backend(format!("seek managed drive ledger: {error}")))?;
        file.write_all(&record)
            .map_err(|error| DriveError::Backend(format!("write managed drive ledger: {error}")))?;
        file.sync_all()
            .map_err(|error| DriveError::Backend(format!("sync managed drive ledger: {error}")))?;
        Ok(())
    }
}

fn ledger_checksum(bytes: &[u8]) -> [u8; LEDGER_CHECKSUM_BYTES] {
    Sha256::digest(bytes).into()
}

fn parse_ledger(bytes: &[u8], binding: &str) -> Result<Option<u32>, DriveError> {
    if bytes.len() != LEDGER_BYTES {
        return Err(DriveError::Backend(
            "managed drive ledger has an invalid size".to_owned(),
        ));
    }
    if bytes.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    if bytes[..LEDGER_MAGIC.len()] != LEDGER_MAGIC[..] {
        return Err(DriveError::Backend(
            "reserved engine ledger device contains foreign data; refusing to use the thin pool"
                .to_owned(),
        ));
    }
    let expected_checksum = ledger_checksum(&bytes[..LEDGER_CHECKSUM_OFFSET]);
    if !bytes[LEDGER_CHECKSUM_OFFSET..]
        .iter()
        .zip(expected_checksum.iter())
        .all(|(actual, expected)| actual == expected)
    {
        return Err(DriveError::Backend(
            "managed drive ledger checksum is invalid; refusing to use the thin pool".to_owned(),
        ));
    }
    let version = u32::from_le_bytes(bytes[16..20].try_into().expect("4 bytes"));
    if version != LEDGER_VERSION {
        return Err(DriveError::Backend(format!(
            "unsupported managed drive ledger version {version}"
        )));
    }
    let last_allocated = u32::from_le_bytes(bytes[20..24].try_into().expect("4 bytes"));
    if last_allocated >= LEDGER_THIN_ID {
        return Err(DriveError::Backend(
            "managed drive ledger contains an invalid thin id".to_owned(),
        ));
    }
    let binding_len = u16::from_le_bytes(bytes[24..26].try_into().expect("2 bytes")) as usize;
    let end = LEDGER_HEADER_BYTES
        .checked_add(binding_len)
        .ok_or_else(|| {
            DriveError::Backend("managed drive ledger binding length overflows".to_owned())
        })?;
    if end > LEDGER_CHECKSUM_OFFSET {
        return Err(DriveError::Backend(
            "managed drive ledger binding is truncated".to_owned(),
        ));
    }
    let stored = std::str::from_utf8(&bytes[LEDGER_HEADER_BYTES..end])
        .map_err(|_| DriveError::Backend("managed drive ledger binding is not UTF-8".to_owned()))?;
    if stored != binding {
        return Err(DriveError::Backend(
            "managed drive ledger belongs to a different dm-thin pool".to_owned(),
        ));
    }
    Ok(Some(last_allocated))
}

fn ledger_table_matches(table: &str, pool: &str) -> bool {
    table.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(2).is_some_and(|target| *target == "thin")
            && fields.get(3).is_some_and(|name| *name == pool)
            && fields.get(4).and_then(|value| value.parse::<u32>().ok()) == Some(LEDGER_THIN_ID)
    })
}

pub(crate) fn validate_dm_name(name: &str) -> Result<(), DriveError> {
    if name.is_empty() || name.len() > 127 {
        return Err(DriveError::Backend(format!(
            "invalid device-mapper name length: {name:?}"
        )));
    }
    let mut bytes = name.bytes();
    let first = bytes.next().expect("non-empty");
    if !first.is_ascii_alphanumeric() {
        return Err(DriveError::Backend(format!(
            "invalid device-mapper name: {name:?}"
        )));
    }
    if !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'_' | b'.' | b'-'))
    {
        return Err(DriveError::Backend(format!(
            "invalid device-mapper name: {name:?}"
        )));
    }
    Ok(())
}

fn validate_device_path(device: &Path) -> Result<(), DriveError> {
    let name = device
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DriveError::Backend("invalid device path".to_owned()))?;
    validate_dm_name(name)?;
    if device.parent() != Some(Path::new("/dev/mapper")) {
        return Err(DriveError::Backend(format!(
            "refusing to operate on device outside /dev/mapper: {}",
            device.display()
        )));
    }
    Ok(())
}

fn validate_key_length(key: &[u8]) -> Result<(), DriveError> {
    if key.len() != (LUKS_KEY_SIZE_BITS / 8) as usize {
        return Err(DriveError::Backend(format!(
            "LUKS passphrase must be {} bytes",
            LUKS_KEY_SIZE_BITS / 8
        )));
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<String, DriveError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| DriveError::Backend("device path is not valid UTF-8".to_owned()))
}

fn parse_dm_uuid(output: &[u8]) -> Result<String, DriveError> {
    let output = std::str::from_utf8(output).map_err(|_| {
        DriveError::Backend("dm-thin pool UUID output is not valid UTF-8".to_owned())
    })?;
    // dmsetup emits one report row terminated by a newline. Remove only that
    // terminator so an additional row or an embedded newline cannot become
    // part of the durable pool binding.
    let uuid = output.strip_suffix('\n').unwrap_or(output);
    if uuid.is_empty()
        || uuid == "-"
        || uuid
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(DriveError::Backend(
            "dm-thin pool UUID is missing or contains control/separator characters".to_owned(),
        ));
    }
    Ok(uuid.to_owned())
}

fn resolve_binary(name: &str, package: &str) -> Result<PathBuf, DriveError> {
    // Prefer fixed, root-owned system locations over an inherited PATH so a
    // writable PATH entry cannot redirect a privileged engine command.
    for directory in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
        let candidate = Path::new(directory).join(name);
        if candidate.is_file() && trusted_binary(&candidate, true)? {
            return Ok(candidate);
        }
    }
    if let Ok(path) = which::which(name) {
        if trusted_binary(&path, true)? {
            return Ok(path);
        }
        return Err(DriveError::Backend(format!(
            "managed drive tool {name} ({package}) resolved to an untrusted path"
        )));
    }
    Err(DriveError::Backend(format!(
        "managed drives require {name} ({package}); it was not found in /usr/sbin:/sbin:/usr/bin:/bin or a trusted PATH entry"
    )))
}

fn trusted_binary(path: &Path, require_root_owner: bool) -> Result<bool, DriveError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let resolved = std::fs::canonicalize(path).map_err(|error| {
            DriveError::Backend(format!("inspect managed drive tool {path:?}: {error}"))
        })?;
        let metadata = std::fs::metadata(&resolved).map_err(|error| {
            DriveError::Backend(format!("inspect managed drive tool {path:?}: {error}"))
        })?;
        if !metadata.is_file() {
            return Ok(false);
        }
        if metadata.permissions().mode() & 0o022 != 0 {
            return Ok(false);
        }
        if require_root_owner && metadata.uid() != 0 {
            return Ok(false);
        }
        if require_root_owner {
            let mut parent = resolved.parent();
            while let Some(directory) = parent {
                let metadata = std::fs::symlink_metadata(directory).map_err(|error| {
                    DriveError::Backend(format!(
                        "inspect managed drive tool directory {directory:?}: {error}"
                    ))
                })?;
                if !metadata.is_dir()
                    || metadata.uid() != 0
                    || metadata.permissions().mode() & 0o022 != 0
                {
                    return Ok(false);
                }
                if directory == Path::new("/") {
                    break;
                }
                parent = directory.parent();
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        let _ = require_root_owner;
    }
    Ok(true)
}

/// Arguments for `cryptsetup luksFormat`.
///
/// `iter_time_ms` maps to `--iter-time`, which only changes how much CPU the
/// header's KDF is calibrated for; the header stays LUKS2 + AES-XTS and the
/// cost is recorded in the header, so reopening a cheaply formatted volume is
/// cheap too. `None` keeps cryptsetup's default.
fn luks_format_args(
    device: &str,
    key_len: usize,
    drive_id: &str,
    iter_time_ms: Option<u64>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "luksFormat".to_owned(),
        "--type".to_owned(),
        "luks2".to_owned(),
        "--uuid".to_owned(),
        drive_id.to_owned(),
        "--batch-mode".to_owned(),
        "--key-file".to_owned(),
        "-".to_owned(),
        "--keyfile-size".to_owned(),
        key_len.to_string(),
        "--cipher".to_owned(),
        "aes-xts-plain64".to_owned(),
        "--key-size".to_owned(),
        LUKS_KEY_SIZE_BITS.to_string(),
        "--pbkdf".to_owned(),
        "argon2id".to_owned(),
    ];
    if let Some(iter_time_ms) = iter_time_ms {
        args.push("--iter-time".to_owned());
        args.push(iter_time_ms.to_string());
    }
    args.push(device.to_owned());
    args
}

fn command_failure(command: &str, stderr: &str, code: Option<i32>) -> DriveError {
    let stderr: String = stderr.chars().take(MAX_STDERR_CHARS).collect();
    let code = code.map_or_else(|| "signal".to_owned(), |code| code.to_string());
    if stderr.is_empty() {
        DriveError::Backend(format!("{command} failed with exit status {code}"))
    } else {
        DriveError::Backend(format!(
            "{command} failed with exit status {code}: {stderr}"
        ))
    }
}

fn run_checked(
    binary: &Path,
    args: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output, DriveError> {
    let output = run_output(binary, args, stdin, timeout)?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = stderr_text(&output);
    let command = format!("{} {}", binary.display(), display_args(args));
    Err(command_failure(&command, &stderr, output.status.code()))
}

fn run_output(
    binary: &Path,
    args: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output, DriveError> {
    run_output_with_pid_hook(binary, args, stdin, timeout, None)
}

/// Test-only seam: runs the exact same helper as production callers but
/// also reports the child's pid so a test can prove it was actually killed
/// and reaped, not merely abandoned.
#[cfg(test)]
fn run_output_capturing_pid(
    binary: &Path,
    args: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> (Result<Output, DriveError>, u32) {
    let mut pid = 0_u32;
    let result = run_output_with_pid_hook(binary, args, stdin, timeout, Some(&mut pid));
    (result, pid)
}

fn run_output_with_pid_hook(
    binary: &Path,
    args: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
    pid_hook: Option<&mut u32>,
) -> Result<Output, DriveError> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/sbin:/sbin:/usr/bin:/bin")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Every managed-drive command gets its own process group so a
        // timeout can kill a wrapper script together with whatever it
        // forked or exec'd, not just the immediate pid.
        command.process_group(0);
    }

    let mut child = command.spawn().map_err(|error| {
        DriveError::Backend(format!(
            "failed to execute {} {}: {error}",
            binary.display(),
            display_args(args)
        ))
    })?;
    let pid = child.id();
    if let Some(slot) = pid_hook {
        *slot = pid;
    }

    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let input = input.to_vec();
        // Write on a dedicated thread: a wedged child that never drains its
        // key-material pipe must not block the deadline wait below on a
        // full pipe buffer.
        thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }

    let (done_tx, done_rx) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let result = child.wait_with_output();
        let _ = done_tx.send(());
        result
    });

    let command_text = format!("{} {}", binary.display(), display_args(args));
    match done_rx.recv_timeout(timeout) {
        Ok(()) => waiter.join().unwrap_or_else(|_| {
            Err(std::io::Error::other(format!(
                "internal error: waiter thread for {command_text} panicked"
            )))
        }),
        Err(mpsc::RecvTimeoutError::Disconnected) => waiter.join().unwrap_or_else(|_| {
            Err(std::io::Error::other(format!(
                "internal error: waiter thread for {command_text} panicked"
            )))
        }),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            kill_process_group(pid);
            // The process is dying or dead, so the waiter thread should
            // report back almost immediately; cap the wait so a stuck pipe
            // reader (e.g. an escaped grandchild outside the process group
            // still holding a pipe open) can never hang this call forever.
            // If the cap is hit the waiter thread is left to finish its own
            // `wait()` call later so no zombie survives; this call still
            // returns promptly as a timeout failure.
            let _ = done_rx.recv_timeout(Duration::from_secs(10));
            return Err(DriveError::Backend(format!(
                "{command_text} timed out after {timeout:?} and was killed"
            )));
        }
    }
    .map_err(|error| DriveError::Backend(format!("failed to wait for {command_text}: {error}")))
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    // SAFETY: `libc::kill` accepts any pid/pgid value and reports failure
    // (e.g. `ESRCH` once the target has already exited) via its return
    // value rather than undefined behavior.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

fn display_args(args: &[String]) -> String {
    // No argument ever contains key material; callers pass paths, validated
    // names, and numeric device ids only.
    args.join(" ")
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

fn is_missing_error(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains("not found")
        || stderr.contains("no such device")
        || stderr.contains("does not exist")
        || stderr.contains("no device")
}
fn is_missing_thin_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    is_missing_error(stderr)
        || lower.contains("couldn't create thin device")
        || lower.contains("could not create thin device")
        || lower.contains("cannot create thin device")
        || lower.contains("failed to create thin device")
        || lower.contains("couldn't open thin internal device")
        || lower.contains("could not open thin internal device")
        || lower.contains("couldn't open thin device")
        || lower.contains("could not open thin device")
}

fn device_exists(dmsetup: &Path, name: &str) -> Result<bool, DriveError> {
    let output = run_output(
        dmsetup,
        &[
            "info".to_owned(),
            "--noheadings".to_owned(),
            "--columns".to_owned(),
            "-o".to_owned(),
            "name".to_owned(),
            name.to_owned(),
        ],
        None,
        DEFAULT_COMMAND_TIMEOUT,
    )?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = stderr_text(&output);
    if is_missing_error(&stderr) {
        return Ok(false);
    }
    Err(command_failure(
        "dmsetup info",
        &stderr,
        output.status.code(),
    ))
}

fn parse_pool_table(table: &str) -> Result<u64, DriveError> {
    let mut block_size = None;
    for line in table.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(2) != Some(&"thin-pool") {
            continue;
        }
        if block_size.is_some() {
            return Err(DriveError::Backend(
                "dm-thin pool reports multiple thin-pool targets".to_owned(),
            ));
        }
        let sectors = fields
            .get(5)
            .ok_or_else(|| {
                DriveError::Backend("dm-thin pool table is missing its data block size".to_owned())
            })?
            .parse::<u64>()
            .map_err(|_| {
                DriveError::Backend("dm-thin pool data block size is not numeric".to_owned())
            })?;
        if sectors == 0 {
            return Err(DriveError::Backend(
                "dm-thin pool reports a zero data block size".to_owned(),
            ));
        }
        block_size = Some(sectors);
    }
    block_size.ok_or_else(|| {
        DriveError::Backend("configured thin pool is not a dm-thin pool target".to_owned())
    })
}

fn parse_pool_status(status: &str) -> Result<(u64, u64, u64, u64, bool), DriveError> {
    let mut parsed = None;
    for line in status.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(2) != Some(&"thin-pool") {
            continue;
        }
        if parsed.is_some() {
            return Err(DriveError::Backend(
                "dm-thin pool reports multiple thin-pool targets".to_owned(),
            ));
        }
        if fields.first() == Some(&"Fail") {
            return Err(DriveError::Backend(
                "dm-thin pool metadata is in a failed state".to_owned(),
            ));
        }
        let (metadata_used, metadata_total) = parse_block_pair(
            fields.get(4).copied().ok_or_else(|| {
                DriveError::Backend("dm-thin pool status is missing metadata usage".to_owned())
            })?,
            "metadata",
        )?;
        let (data_used, data_total) = parse_block_pair(
            fields.get(5).copied().ok_or_else(|| {
                DriveError::Backend("dm-thin pool status is missing data usage".to_owned())
            })?,
            "data",
        )?;
        let needs_check = fields.get(6..).unwrap_or_default().contains(&"needs_check");
        parsed = Some((
            metadata_used,
            metadata_total,
            data_used,
            data_total,
            needs_check,
        ));
    }
    parsed.ok_or_else(|| {
        DriveError::Backend("configured thin pool does not report thin-pool status".to_owned())
    })
}

fn parse_block_pair(value: &str, label: &str) -> Result<(u64, u64), DriveError> {
    let (used, total) = value
        .split_once('/')
        .ok_or_else(|| DriveError::Backend(format!("dm-thin pool {label} usage is malformed")))?;
    let used = used
        .parse::<u64>()
        .map_err(|_| DriveError::Backend(format!("dm-thin pool {label} usage is malformed")))?;
    let total = total
        .parse::<u64>()
        .map_err(|_| DriveError::Backend(format!("dm-thin pool {label} usage is malformed")))?;
    if total == 0 {
        return Err(DriveError::Backend(format!(
            "dm-thin pool reports zero {label} blocks"
        )));
    }
    Ok((used, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_strictly_validated() {
        assert!(validate_dm_name("aenv-drive-abc").is_ok());
        assert!(validate_dm_name("aenv-drive-abc-crypt").is_ok());
        assert!(validate_dm_name("").is_err());
        assert!(validate_dm_name("../evil").is_err());
        assert!(validate_dm_name("name with space").is_err());
        assert!(validate_dm_name("-leading").is_err());
        assert!(validate_dm_name(&"a".repeat(128)).is_err());
    }

    #[test]
    fn dm_uuid_parser_requires_one_nonempty_line() {
        assert!(parse_dm_uuid(b"").is_err());
        assert!(parse_dm_uuid(b"-\n").is_err());
        assert!(parse_dm_uuid(b"-").is_err());
        assert!(parse_dm_uuid(b"operator id\n").is_err());
        assert!(parse_dm_uuid(b"operator\tid\n").is_err());
        assert!(parse_dm_uuid(b"operator\x00id\n").is_err());
        assert!(parse_dm_uuid(b"operator\nother\n").is_err());
        assert!(parse_dm_uuid(&[0xff, b'\n']).is_err());
        assert_eq!(
            parse_dm_uuid(b"operator:team@example_42+disk\n").unwrap(),
            "operator:team@example_42+disk"
        );
    }

    #[test]
    fn ledger_checksum_rejects_torn_record() {
        let binding = "name:pool\nuuid:operator-42";
        let mut bytes = vec![0_u8; LEDGER_BYTES];
        bytes[..LEDGER_MAGIC.len()].copy_from_slice(LEDGER_MAGIC);
        bytes[16..20].copy_from_slice(&LEDGER_VERSION.to_le_bytes());
        bytes[20..24].copy_from_slice(&7_u32.to_le_bytes());
        bytes[24..26].copy_from_slice(&(binding.len() as u16).to_le_bytes());
        bytes[LEDGER_HEADER_BYTES..LEDGER_HEADER_BYTES + binding.len()]
            .copy_from_slice(binding.as_bytes());
        let checksum = ledger_checksum(&bytes[..LEDGER_CHECKSUM_OFFSET]);
        bytes[LEDGER_CHECKSUM_OFFSET..].copy_from_slice(&checksum);
        assert_eq!(parse_ledger(&bytes, binding).unwrap(), Some(7));

        bytes[20] ^= 1;
        assert!(parse_ledger(&bytes, binding).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn trusted_binary_checks_actual_target_metadata() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("tool");
        std::fs::write(&path, b"not an executable").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(trusted_binary(&path, false).unwrap());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(!trusted_binary(&path, false).unwrap());

        assert!(trusted_binary(Path::new("/bin/sh"), true).unwrap());
    }

    #[test]
    fn pool_table_parses_block_size_in_sectors() {
        let table = "0 209715200 thin-pool 252:0 252:1 128 0 1 skip_block_zeroing\n";
        assert_eq!(parse_pool_table(table).unwrap(), 128);
        assert!(parse_pool_table("0 1000 linear 8:0 0").is_err());
        assert!(parse_pool_table("0 1000 thin-pool 252:0 252:1 0 0").is_err());
    }

    #[test]
    fn pool_status_parses_usage_and_needs_check() {
        let status = "0 209715200 thin-pool 1 1/8192 96/524288 - rw discard_passdown\n";
        assert_eq!(
            parse_pool_status(status).unwrap(),
            (1, 8192, 96, 524288, false)
        );

        let needs_check = "0 209715200 thin-pool 1 8192/8192 524288/524288 - needs_check rw\n";
        assert!(parse_pool_status(needs_check).unwrap().4);

        assert!(parse_pool_status("0 1 thin-pool 1 bad 0/1 -").is_err());
        assert!(parse_pool_status("0 1 linear 8:0 0").is_err());
    }

    #[test]
    fn non_utf8_or_outside_mapper_paths_are_rejected() {
        assert!(validate_device_path(Path::new("/dev/mapper/aenv-drive-abc")).is_ok());
        assert!(validate_device_path(Path::new("/tmp/aenv-drive-abc")).is_err());
        assert!(validate_device_path(Path::new("/dev/mapper/../evil")).is_err());
    }

    #[test]
    fn missing_tool_errors_are_recognized() {
        assert!(is_missing_error("Device foo not found"));
        assert!(is_missing_error("No such device or address"));
        assert!(is_missing_thin_error("Could not create thin device"));
        assert!(is_missing_thin_error("Couldn't open thin internal device"));
        assert!(is_missing_thin_error("thin device does not exist"));
        assert!(!is_missing_error("Device or resource busy"));
    }

    #[test]
    fn run_output_returns_real_stdout_within_deadline() {
        let output = run_output(
            Path::new("/bin/echo"),
            &["hello".to_owned()],
            None,
            Duration::from_secs(5),
        )
        .expect("a fast command must succeed well inside its deadline");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn run_output_times_out_kills_and_reaps_a_hung_child() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let marker = temporary.path().join("marker");
        let script = temporary.path().join("hang.sh");
        // SIGTERM is trapped away so only SIGKILL (what a timeout must send)
        // can stop this script; it only writes the marker if it ever
        // finishes its sleep, which a correct timeout must prevent.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ntrap '' TERM\nsleep 5\ntouch {}\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let start = std::time::Instant::now();
        let (result, pid) =
            run_output_capturing_pid(&script, &[], None, Duration::from_millis(200));
        let elapsed = start.elapsed();

        let error = result.expect_err("a hung command must be a typed failure, never a success");
        assert!(
            error.detail().contains("timed out"),
            "timeout detail text missing: {}",
            error.detail()
        );
        assert_eq!(
            error.to_string(),
            "managed drive backend failure",
            "public-facing text must stay sanitized, never echo the host script path"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "run_output did not return promptly after the deadline: {elapsed:?}"
        );

        // Give the killed process a moment to actually exit, then confirm it
        // never reached the `touch` past its 5s sleep.
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            !marker.exists(),
            "child process was not actually killed before completing its sleep"
        );

        // A zombie still answers a signal-0 probe; a reaped process does
        // not. `pid` is the process group leader (we set `process_group(0)`
        // for every spawned command), so this also proves the group member
        // itself, not just some other descendant, was reaped.
        let still_present = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        assert!(
            !still_present,
            "process {pid} was killed but left as an unreaped zombie"
        );
    }
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    #[test]
    fn luks_format_args_keep_production_shape_without_iter_time() {
        let args = luks_format_args("/dev/mapper/x", 64, "uuid", None);
        assert_eq!(args[0], "luksFormat");
        assert!(args.contains(&"--type".to_string()));
        assert!(args.contains(&"luks2".to_string()));
        assert!(args.contains(&"argon2id".to_string()));
        assert!(!args.contains(&"--iter-time".to_string()));
        assert_eq!(args.last().unwrap(), "/dev/mapper/x");
    }

    #[test]
    fn luks_format_args_carry_a_test_iter_time() {
        let args = luks_format_args("/dev/mapper/x", 64, "uuid", Some(50));
        let idx = args
            .iter()
            .position(|a| a == "--iter-time")
            .expect("iter-time flag");
        assert_eq!(args[idx + 1], "50");
    }
}
