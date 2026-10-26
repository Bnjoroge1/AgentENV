//! Durable drive catalog (RocksDB-backed) and deterministic dm device naming.
//!
//! The catalog lives in a [`LocalKvStore`] (RocksDB) directory, `catalog.db`,
//! using [`LocalStoreDurability::Sync`] for every write so a crash cannot
//! leave a half-written transition: each row transition is one synced put,
//! row removal is one synced delete, and an insert that must also advance
//! the `next_thin_id` counter uses one atomic batch so a crash between the
//! two writes can never be observed (either both land after reopen or
//! neither does). Rows are serialized `StoredDrive` values containing
//! wrapped key material, never plaintext keys.
//!
//! The master key (`secrets/master.key`) and pool-identity binding
//! (`pool-id`) remain plain files next to the catalog directory: together
//! with the in-pool `aenv-drive-ledger` device they are the identity set
//! that protects against a stale or foreign catalog, and their fail-closed
//! semantics are unchanged by the catalog's move off `state.json`. Device
//! names are derived from the canonical drive UUID; no caller-supplied text
//! reaches a dm/cryptsetup command line.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::local_store::{LocalKvBatchOp, LocalKvStore, LocalStoreDurability};

use super::crypto::DriveKeyEnvelope;
use super::{DriveError, DriveFilesystem, DriveRecord, DriveState};

pub(crate) const IDENTITY_FILE: &str = "pool-id";
/// Engine ledger occupies the top dm-thin device id; drive allocations stop
/// below it so a restored catalog can never format the ledger.
pub(crate) const MAX_THIN_ID: u32 = super::engine::LEDGER_THIN_ID - 1;

/// Generic cap applied when reading any small private file under the drive
/// state directory (currently just `pool-id`; the catalog itself is
/// RocksDB, not a flat file read in one shot).
const MAX_PRIVATE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEVICE_PREFIX: &str = "aenv-drive-";

/// Name of the RocksDB catalog directory under the drive `state_dir`,
/// alongside `secrets/master.key` and `pool-id`.
const CATALOG_DIR: &str = "catalog.db";
/// Catalog schema version recorded at [`META_VERSION_KEY`]. Bumped only by a
/// deliberate migration; any other value fails closed instead of guessing
/// at a layout it was not written for.
const CATALOG_VERSION: u32 = 1;
const DRIVE_KEY_PREFIX: &str = "v1/drive/";
const META_VERSION_KEY: &[u8] = b"v1/meta/version";
const META_NEXT_THIN_ID_KEY: &[u8] = b"v1/meta/next_thin_id";

/// Durable marker for how far thin-volume provisioning reached for a
/// catalog row, persisted independently of [`DriveState`] so a crash
/// between durable engine steps can be told apart from a pre-existing
/// foreign thin volume that happens to occupy the same numeric id.
///
/// Only `Creating`/`Failed`/`Deleting` rows may carry a stage other than
/// `Formatted`; `Ready`/`Reserved`/`Attached` rows always reached
/// `Formatted` to get there (enforced by [`StoredDrive::validate`]).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AllocationStage {
    /// No provisioning attempt has touched the engine for this row yet.
    /// A row at this stage never authorizes a numeric (headerless)
    /// deletion: any blank volume coinciding with its `thin_id` is
    /// necessarily foreign.
    #[default]
    None,
    /// Persisted before calling `allocate_thin_volume`. By itself this
    /// only proves intent, not success: see `drive::headerless_volume_is_ours`
    /// for how a crash exactly after `allocate_thin_volume` returns `Ok`
    /// but before the `Allocated` marker is persisted is still resolved
    /// correctly using the engine ledger high-water mark.
    Intent,
    /// Persisted after `allocate_thin_volume` returned `Ok`. The thin
    /// volume at `thin_id` is proven ours: a strict allocate only
    /// succeeds when nothing previously claimed that id.
    Allocated,
    /// Persisted after `format_luks` returned `Ok`. From this point the
    /// LUKS header UUID is the only trusted ownership proof; a missing or
    /// mismatched header on a `Formatted` row is a hard integrity failure,
    /// never a numeric-delete window.
    Formatted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredDrive {
    pub id: String,
    pub size_mb: u64,
    pub encrypted: bool,
    pub filesystem: DriveFilesystem,
    pub ephemeral: bool,
    pub state: DriveState,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub status_message: Option<String>,
    pub thin_id: u32,
    #[serde(default)]
    pub key: Option<DriveKeyEnvelope>,
    /// Durable crash-recovery marker; see [`AllocationStage`]. No
    /// `#[serde(default)]`: this is an unmerged feature with no legacy
    /// catalog to stay compatible with, so a record missing the field
    /// fails closed instead of silently defaulting to `None`.
    pub allocation_stage: AllocationStage,
}

impl StoredDrive {
    pub(crate) fn record(&self) -> DriveRecord {
        DriveRecord {
            id: self.id.clone(),
            size_mb: self.size_mb,
            encrypted: self.encrypted,
            filesystem: self.filesystem,
            ephemeral: self.ephemeral,
            state: self.state,
            created_at: self.created_at,
            sandbox_id: self.sandbox_id.clone(),
            read_only: self.read_only,
            lease_id: self.lease_id.clone(),
            status_message: self.status_message.clone(),
        }
    }

    pub(crate) fn thin_name(&self) -> Result<String, DriveError> {
        thin_name(&self.id)
    }

    pub(crate) fn mapper_name(&self) -> Result<String, DriveError> {
        mapper_name(&self.id)
    }

    pub(crate) fn validate(&self) -> Result<(), DriveError> {
        let uuid = canonical_uuid(&self.id)?;
        if self.id != uuid.hyphenated().to_string() {
            return Err(DriveError::Backend(
                "drive catalog contains a non-canonical drive id".to_owned(),
            ));
        }
        if self.size_mb == 0 {
            return Err(DriveError::Backend(format!(
                "drive catalog entry {} has zero size",
                self.id
            )));
        }
        if self.thin_id == 0 || self.thin_id > MAX_THIN_ID {
            return Err(DriveError::Backend(format!(
                "drive catalog entry {} has invalid thin device id {}",
                self.id, self.thin_id
            )));
        }
        if !self.encrypted {
            return Err(DriveError::Backend(format!(
                "drive catalog entry {} is not encrypted",
                self.id
            )));
        }
        if self.key.is_none() {
            return Err(DriveError::Backend(format!(
                "drive catalog entry {} is encrypted but has no wrapped key",
                self.id
            )));
        }
        match self.state {
            DriveState::Reserved | DriveState::Attached => {
                if self
                    .sandbox_id
                    .as_deref()
                    .is_none_or(|owner| owner.is_empty())
                {
                    return Err(DriveError::Backend(format!(
                        "drive catalog entry {} is {:?} without an owning sandbox",
                        self.id, self.state
                    )));
                }
                if self
                    .lease_id
                    .as_deref()
                    .is_none_or(|lease| lease.is_empty())
                {
                    return Err(DriveError::Backend(format!(
                        "drive catalog entry {} is {:?} without a lease",
                        self.id, self.state
                    )));
                }
            }
            DriveState::Creating
            | DriveState::Ready
            | DriveState::Deleting
            | DriveState::Failed => {
                if self.sandbox_id.is_some() || self.lease_id.is_some() || self.read_only {
                    return Err(DriveError::Backend(format!(
                        "drive catalog entry {} has an owner while {:?}",
                        self.id, self.state
                    )));
                }
            }
        }
        if matches!(
            self.state,
            DriveState::Ready | DriveState::Reserved | DriveState::Attached
        ) && self.allocation_stage != AllocationStage::Formatted
        {
            // These states are only reached after provisioning completed
            // end to end; a headerless/blank volume must never be mistaken
            // for one of them.
            return Err(DriveError::Backend(format!(
                "drive catalog entry {} is {:?} without a completed allocation marker",
                self.id, self.state
            )));
        }
        Ok(())
    }
}

/// In-memory cache of the catalog, guarded by `DriveManagerInner::state`'s
/// mutex. Every mutation is written through to the RocksDB catalog (see the
/// `put_row`/`insert_row`/`delete_row` family below) before the in-memory
/// copy is treated as committed by the caller, matching the "persist before
/// side effects" rule used everywhere else in this module.
#[derive(Clone, Debug)]
pub(crate) struct StateFile {
    pub next_thin_id: u32,
    pub drives: Vec<StoredDrive>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            next_thin_id: 1,
            drives: Vec::new(),
        }
    }
}

impl StateFile {
    pub(crate) fn validate(&self) -> Result<(), DriveError> {
        if self.next_thin_id == 0 {
            return Err(DriveError::Backend(
                "managed drive catalog has an invalid next thin device id".to_owned(),
            ));
        }
        let mut ids = std::collections::HashSet::with_capacity(self.drives.len());
        let mut thin_ids = std::collections::HashSet::with_capacity(self.drives.len());
        for drive in &self.drives {
            drive.validate()?;
            if !ids.insert(drive.id.as_str()) {
                return Err(DriveError::Backend(format!(
                    "managed drive catalog contains duplicate drive id {}",
                    drive.id
                )));
            }
            if !thin_ids.insert(drive.thin_id) {
                return Err(DriveError::Backend(format!(
                    "managed drive catalog contains duplicate thin device id {}",
                    drive.thin_id
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn allocate_thin_id(&mut self) -> Result<u32, DriveError> {
        let used: std::collections::HashSet<u32> =
            self.drives.iter().map(|drive| drive.thin_id).collect();
        let mut candidate = self.next_thin_id.max(1);
        while used.contains(&candidate) {
            candidate = candidate.checked_add(1).ok_or_else(|| {
                DriveError::Backend("dm-thin device id space exhausted".to_owned())
            })?;
        }
        if candidate > MAX_THIN_ID {
            return Err(DriveError::Backend(
                "dm-thin device id space exhausted".to_owned(),
            ));
        }
        self.next_thin_id = candidate
            .checked_add(1)
            .ok_or_else(|| DriveError::Backend("dm-thin device id space exhausted".to_owned()))?;
        Ok(candidate)
    }

    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.drives.iter().position(|drive| drive.id == id)
    }
}

pub(crate) fn canonical_uuid(value: &str) -> Result<Uuid, DriveError> {
    let value = value.trim();
    let parsed = Uuid::parse_str(value)
        .map_err(|_| DriveError::Invalid(format!("drive id is not a UUID: {value}")))?;
    if parsed.hyphenated().to_string() != value {
        return Err(DriveError::Invalid(format!(
            "drive id must be a canonical lowercase hyphenated UUID: {value}"
        )));
    }
    Ok(parsed)
}

pub(crate) fn thin_name(drive_id: &str) -> Result<String, DriveError> {
    let uuid = canonical_uuid(drive_id)?;
    Ok(format!("{DEVICE_PREFIX}{}", uuid.simple()))
}

pub(crate) fn mapper_name(drive_id: &str) -> Result<String, DriveError> {
    let uuid = canonical_uuid(drive_id)?;
    Ok(format!("{DEVICE_PREFIX}{}-crypt", uuid.simple()))
}

pub(crate) fn identity_path(root: &Path) -> PathBuf {
    root.join(IDENTITY_FILE)
}

/// Path to the RocksDB catalog directory under `root`.
pub(crate) fn catalog_path(root: &Path) -> PathBuf {
    root.join(CATALOG_DIR)
}

/// Validate the durable pool identity, creating it on first use.
///
/// The sentinel is independent of the master key and catalog so losing both
/// (while the thin pool and its volumes survive) cannot be mistaken for a
/// fresh installation and silently reuse numeric thin ids.
pub(crate) fn ensure_pool_identity(
    root: &Path,
    expected: &str,
    allow_create: bool,
) -> Result<(), DriveError> {
    let path = identity_path(root);
    if let Some(bytes) = read_private_file(&path)? {
        return parse_identity(&bytes, expected);
    }
    if !allow_create {
        return Err(DriveError::Backend(
            "managed drive pool identity is missing while drive records exist; restore pool-id with the catalog and master key".to_owned(),
        ));
    }

    let identity = expected.to_owned();
    let mut temporary = tempfile::NamedTempFile::new_in(root).map_err(|error| {
        DriveError::Backend(format!(
            "create temporary managed drive pool identity in {}: {error}",
            root.display()
        ))
    })?;
    set_file_mode(temporary.path())?;
    temporary.write_all(identity.as_bytes()).map_err(|error| {
        DriveError::Backend(format!("write managed drive pool identity: {error}"))
    })?;
    temporary.as_file().sync_all().map_err(|error| {
        DriveError::Backend(format!("sync managed drive pool identity: {error}"))
    })?;
    match temporary.persist_noclobber(&path) {
        Ok(_) => {
            fs::File::open(root)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| {
                    DriveError::Backend(format!(
                        "sync managed drive state directory {}: {error}",
                        root.display()
                    ))
                })?;
            Ok(())
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let bytes = read_private_file(&path)?.ok_or_else(|| {
                DriveError::Backend(
                    "managed drive pool identity disappeared during initialization".to_owned(),
                )
            })?;
            parse_identity(&bytes, expected)
        }
        Err(error) => Err(DriveError::Backend(format!(
            "persist managed drive pool identity {}: {}",
            path.display(),
            error.error
        ))),
    }
}

fn parse_identity(bytes: &[u8], expected: &str) -> Result<(), DriveError> {
    let value = std::str::from_utf8(bytes)
        .map_err(|_| DriveError::Backend("managed drive pool identity is not UTF-8".to_owned()))?
        .trim();
    if value != expected {
        return Err(DriveError::Backend(
            "managed drive state belongs to a different dm-thin pool; refusing to operate"
                .to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn ensure_private_dir(path: &Path) -> Result<(), DriveError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_directory(path, &metadata)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path).map_err(|error| {
                DriveError::Backend(format!(
                    "create managed drive state directory {}: {error}",
                    path.display()
                ))
            })?;
        }
        Err(error) => {
            return Err(DriveError::Backend(format!(
                "inspect managed drive state directory {}: {error}",
                path.display()
            )));
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DriveError::Backend(format!(
            "inspect managed drive state directory {}: {error}",
            path.display()
        ))
    })?;
    validate_directory(path, &metadata)
}

fn validate_directory(path: &Path, metadata: &fs::Metadata) -> Result<(), DriveError> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DriveError::Backend(format!(
            "managed drive state directory {} must be a directory, not a symlink",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let expected_uid = nix::unistd::Uid::effective().as_raw();
        if metadata.uid() != expected_uid {
            return Err(DriveError::Backend(format!(
                "managed drive state directory {} must be owned by uid {expected_uid}, found uid {}",
                path.display(),
                metadata.uid()
            )));
        }
        let mode = metadata.permissions().mode() & 0o7777;
        if mode != 0o700 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|error| {
                DriveError::Backend(format!(
                    "tighten managed drive state directory {} to 0700: {error}",
                    path.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn set_file_mode(path: &Path) -> Result<(), DriveError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
            DriveError::Backend(format!(
                "set managed drive catalog permissions on {}: {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn validate_regular_file(
    metadata: &fs::Metadata,
    path: &Path,
) -> Result<(), DriveError> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DriveError::Backend(format!(
            "managed drive state file {} must be a regular file, not a symlink",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let expected_uid = nix::unistd::Uid::effective().as_raw();
        if metadata.uid() != expected_uid {
            return Err(DriveError::Backend(format!(
                "managed drive state file {} must be owned by uid {expected_uid}, found uid {}",
                path.display(),
                metadata.uid()
            )));
        }
        let mode = metadata.permissions().mode() & 0o7777;
        if mode != 0o600 {
            return Err(DriveError::Backend(format!(
                "managed drive state file {} must have permissions 0600, found {mode:04o}",
                path.display()
            )));
        }
        if metadata.nlink() != 1 {
            return Err(DriveError::Backend(format!(
                "managed drive state file {} must have exactly one hard link",
                path.display()
            )));
        }
    }
    Ok(())
}

fn read_private_file(path: &Path) -> Result<Option<Vec<u8>>, DriveError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(DriveError::Backend(format!(
                "inspect managed drive catalog {}: {error}",
                path.display()
            )));
        }
    };
    validate_regular_file(&metadata, path)?;
    if metadata.len() > MAX_PRIVATE_FILE_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive catalog {} exceeds the maximum size",
            path.display()
        )));
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW protects the final component only; the state directory
        // itself is verified as owned/0700/non-symlinked above, so an attacker
        // able to replace an ancestor must already control the engine uid.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|error| {
        DriveError::Backend(format!(
            "open managed drive catalog {}: {error}",
            path.display()
        ))
    })?;
    let opened = file.metadata().map_err(|error| {
        DriveError::Backend(format!(
            "inspect opened managed drive catalog {}: {error}",
            path.display()
        ))
    })?;
    validate_regular_file(&opened, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if metadata.dev() != opened.dev() || metadata.ino() != opened.ino() {
            return Err(DriveError::Backend(format!(
                "managed drive catalog {} changed identity while being opened",
                path.display()
            )));
        }
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes).map_err(|error| {
        DriveError::Backend(format!(
            "read managed drive catalog {}: {error}",
            path.display()
        ))
    })?;
    if bytes.len() as u64 > MAX_PRIVATE_FILE_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive catalog {} exceeds the maximum size",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

// --- RocksDB catalog CRUD -------------------------------------------------
//
// Keys are UTF-8: `v1/drive/<canonical-lowercase-hyphenated-uuid>` maps to
// the JSON-encoded `StoredDrive` row; `v1/meta/next_thin_id` is the decimal
// ASCII `next_thin_id` counter; `v1/meta/version` is the decimal ASCII
// catalog schema version. All of it lives under one `LocalKvStore` using
// `LocalStoreDurability::Sync`, so every write here is fsynced before the
// call returns.

pub(crate) fn drive_row_key(drive_id: &str) -> Vec<u8> {
    format!("{DRIVE_KEY_PREFIX}{drive_id}").into_bytes()
}

fn encode_row(drive: &StoredDrive) -> Result<Vec<u8>, DriveError> {
    serde_json::to_vec(drive).map_err(|error| {
        DriveError::Backend(format!("serialize managed drive catalog row: {error}"))
    })
}

fn decode_row(key: &[u8], value: &[u8]) -> Result<StoredDrive, DriveError> {
    serde_json::from_slice(value).map_err(|error| {
        DriveError::Backend(format!(
            "managed drive catalog row {} is corrupt: {error}",
            String::from_utf8_lossy(key)
        ))
    })
}

fn parse_meta_u32(bytes: &[u8], what: &str) -> Result<u32, DriveError> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .ok_or_else(|| {
            DriveError::Backend(format!("managed drive catalog {what} marker is corrupt"))
        })
}

/// Open (creating if missing) the RocksDB catalog at `catalog_dir` with the
/// durability every catalog write in this module relies on.
///
/// This is synchronous: `DriveManager::open` is itself synchronous, and the
/// async `LocalKvStore::open` would require driving a nested runtime from
/// there.
pub(crate) fn open_catalog_blocking(catalog_dir: &Path) -> Result<LocalKvStore, DriveError> {
    LocalKvStore::open_blocking(catalog_dir.to_path_buf(), LocalStoreDurability::Sync).map_err(
        |error| {
            DriveError::Backend(format!(
                "open managed drive catalog {}: {error}",
                catalog_dir.display()
            ))
        },
    )
}

/// True once the catalog has completed its first durable write (the schema
/// version marker). Opening a RocksDB directory that does not yet exist
/// auto-creates an empty database as a side effect, so this check — not
/// directory existence — is what distinguishes a genuinely initialized
/// catalog from one that is absent or was lost (the same "catalog present"
/// question `DriveManager::open` used to answer with a `state.json`
/// existence check).
pub(crate) fn is_initialized_blocking(store: &LocalKvStore) -> Result<bool, DriveError> {
    store
        .get_blocking(META_VERSION_KEY.to_vec())
        .map(|value| value.is_some())
        .map_err(|error| {
            DriveError::Backend(format!("read managed drive catalog version: {error}"))
        })
}

/// Initialize a fresh, empty catalog: write the schema version marker and
/// the starting `next_thin_id` counter in one atomic batch, mirroring the
/// old single fsynced `state.json` write for a brand-new catalog.
pub(crate) fn init_blocking(store: &LocalKvStore) -> Result<StateFile, DriveError> {
    let state = StateFile::default();
    let ops = [
        LocalKvBatchOp::put(
            META_VERSION_KEY.to_vec(),
            CATALOG_VERSION.to_string().into_bytes(),
        ),
        LocalKvBatchOp::put(
            META_NEXT_THIN_ID_KEY.to_vec(),
            state.next_thin_id.to_string().into_bytes(),
        ),
    ];
    store.write_batch_blocking(ops).map_err(|error| {
        DriveError::Backend(format!("initialize managed drive catalog: {error}"))
    })?;
    Ok(state)
}

/// Load every row and the `next_thin_id` counter from an initialized
/// catalog. Validates the schema version marker and every row the same way
/// [`StateFile::validate`] always has (zero size, bad thin id range,
/// duplicate thin ids, owner-state consistency, allocation-marker
/// consistency); a corrupt or unparseable row, a missing/garbled meta
/// marker, or an unsupported schema version all fail closed here.
pub(crate) fn load_blocking(store: &LocalKvStore) -> Result<StateFile, DriveError> {
    let version_bytes = store
        .get_blocking(META_VERSION_KEY.to_vec())
        .map_err(|error| {
            DriveError::Backend(format!("read managed drive catalog version: {error}"))
        })?
        .ok_or_else(|| {
            DriveError::Backend("managed drive catalog version marker is missing".to_owned())
        })?;
    let version = parse_meta_u32(&version_bytes, "version")?;
    if version != CATALOG_VERSION {
        return Err(DriveError::Backend(format!(
            "unsupported managed drive catalog version {version}"
        )));
    }

    let next_thin_id_bytes = store
        .get_blocking(META_NEXT_THIN_ID_KEY.to_vec())
        .map_err(|error| {
            DriveError::Backend(format!(
                "read managed drive catalog next thin device id: {error}"
            ))
        })?
        .ok_or_else(|| {
            DriveError::Backend(
                "managed drive catalog is missing its next thin device id marker".to_owned(),
            )
        })?;
    let next_thin_id = parse_meta_u32(&next_thin_id_bytes, "next thin id")?;

    let rows = store
        .scan_prefix_blocking(DRIVE_KEY_PREFIX.as_bytes().to_vec())
        .map_err(|error| DriveError::Backend(format!("scan managed drive catalog: {error}")))?;
    let mut drives = Vec::with_capacity(rows.len());
    for (key, value) in rows {
        let drive = decode_row(&key, &value)?;
        if drive_row_key(&drive.id) != key {
            return Err(DriveError::Backend(format!(
                "managed drive catalog row {} does not match its stored drive id {}",
                String::from_utf8_lossy(&key),
                drive.id
            )));
        }
        drives.push(drive);
    }
    let state = StateFile {
        next_thin_id,
        drives,
    };
    state.validate()?;
    Ok(state)
}

/// Build the atomic batch that makes the durable catalog match `state`.
///
/// The old `state.json` write replaced the entire file, so a row removed
/// from the in-memory catalog disappeared durably in the same step. A
/// RocksDB batch only expresses the keys it names, so the caller's existing
/// keys are diffed first and any key no longer present is deleted in the
/// same batch. That keeps replacement semantics identical: a reopen observes
/// exactly `state`, never a half-applied mix of old and new rows.
fn persist_ops(
    existing_keys: Vec<Vec<u8>>,
    state: &StateFile,
) -> Result<Vec<LocalKvBatchOp>, DriveError> {
    state.validate()?;
    let mut ops = Vec::with_capacity(existing_keys.len() + state.drives.len() + 2);
    ops.push(LocalKvBatchOp::put(
        META_VERSION_KEY.to_vec(),
        CATALOG_VERSION.to_string().into_bytes(),
    ));
    ops.push(LocalKvBatchOp::put(
        META_NEXT_THIN_ID_KEY.to_vec(),
        state.next_thin_id.to_string().into_bytes(),
    ));
    let mut live = std::collections::HashSet::with_capacity(state.drives.len());
    for drive in &state.drives {
        let key = drive_row_key(&drive.id);
        live.insert(key.clone());
        ops.push(LocalKvBatchOp::put(key, encode_row(drive)?));
    }
    for key in existing_keys {
        if !live.contains(&key) {
            ops.push(LocalKvBatchOp::delete(key));
        }
    }
    Ok(ops)
}

/// Durably replace the whole catalog with `state`.
///
/// Async because it runs on request/transition paths; [`persist_blocking`]
/// serves `DriveManager::open` and the allocation-stage marker writes that
/// execute on a `spawn_blocking` thread.
pub(crate) async fn persist(store: &LocalKvStore, state: &StateFile) -> Result<(), DriveError> {
    let existing = store
        .scan_prefix(DRIVE_KEY_PREFIX.as_bytes().to_vec())
        .await
        .map_err(|error| DriveError::Backend(format!("scan managed drive catalog: {error}")))?
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let ops = persist_ops(existing, state)?;
    store
        .write_batch(ops)
        .await
        .map_err(|error| DriveError::Backend(format!("persist managed drive catalog: {error}")))
}

/// Blocking counterpart of [`persist`] for callers already on a dedicated
/// blocking thread.
pub(crate) fn persist_blocking(store: &LocalKvStore, state: &StateFile) -> Result<(), DriveError> {
    let existing = store
        .scan_prefix_blocking(DRIVE_KEY_PREFIX.as_bytes().to_vec())
        .map_err(|error| DriveError::Backend(format!("scan managed drive catalog: {error}")))?
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let ops = persist_ops(existing, state)?;
    store
        .write_batch_blocking(ops)
        .map_err(|error| DriveError::Backend(format!("persist managed drive catalog: {error}")))
}

/// Blocking single-row write, used by the state-module tests and available to
/// synchronous catalog maintenance.
#[cfg(test)]
pub(crate) fn put_row_blocking(
    store: &LocalKvStore,
    drive: &StoredDrive,
) -> Result<(), DriveError> {
    drive.validate()?;
    let value = encode_row(drive)?;
    store
        .write_batch_blocking([LocalKvBatchOp::put(drive_row_key(&drive.id), value)])
        .map_err(|error| DriveError::Backend(format!("persist managed drive catalog row: {error}")))
}

/// Insert a newly allocated row together with the advanced `next_thin_id`
/// counter in one atomic batch: a crash between the two writes can never be
/// observed, either both are visible after reopen or neither is.
pub(crate) async fn insert_row(
    store: &LocalKvStore,
    drive: &StoredDrive,
    next_thin_id: u32,
) -> Result<(), DriveError> {
    drive.validate()?;
    let value = encode_row(drive)?;
    let ops = [
        LocalKvBatchOp::put(drive_row_key(&drive.id), value),
        LocalKvBatchOp::put(
            META_NEXT_THIN_ID_KEY.to_vec(),
            next_thin_id.to_string().into_bytes(),
        ),
    ];
    store
        .write_batch(ops)
        .await
        .map_err(|error| DriveError::Backend(format!("persist managed drive catalog row: {error}")))
}

/// Advance the durable `next_thin_id` counter without touching any row.
/// Used by `DriveManager::open` to advance a stale catalog past the in-pool
/// ledger's high-water mark before any create can run.
pub(crate) fn put_next_thin_id_blocking(
    store: &LocalKvStore,
    next_thin_id: u32,
) -> Result<(), DriveError> {
    store
        .write_batch_blocking([LocalKvBatchOp::put(
            META_NEXT_THIN_ID_KEY.to_vec(),
            next_thin_id.to_string().into_bytes(),
        )])
        .map_err(|error| {
            DriveError::Backend(format!(
                "advance managed drive catalog next thin device id: {error}"
            ))
        })
}

/// Blocking counterpart of [`delete_row`], used only by tests that restore
/// a stale catalog by rewriting rows through the store API while the
/// manager is closed.
#[cfg(test)]
pub(crate) fn delete_row_blocking(store: &LocalKvStore, drive_id: &str) -> Result<(), DriveError> {
    store
        .write_batch_blocking([LocalKvBatchOp::delete(drive_row_key(drive_id))])
        .map_err(|error| DriveError::Backend(format!("delete managed drive catalog row: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_drive() -> StoredDrive {
        StoredDrive {
            id: "018f3f6e-7a4d-7b2c-8f19-2d5e3a4b6c7d".to_owned(),
            size_mb: 64,
            encrypted: true,
            filesystem: DriveFilesystem::Ext4,
            ephemeral: false,
            state: DriveState::Ready,
            created_at: Utc::now(),
            sandbox_id: None,
            read_only: false,
            lease_id: None,
            status_message: None,
            thin_id: 1,
            key: Some(DriveKeyEnvelope {
                algorithm: "AES-256-GCM".to_owned(),
                nonce: "AAAAAAAAAAAAAAAA".to_owned(),
                ciphertext: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            }),
            allocation_stage: AllocationStage::Formatted,
        }
    }

    #[test]
    fn names_are_deterministic_and_reject_non_uuids() {
        let drive = sample_drive();
        assert_eq!(
            drive.thin_name().unwrap(),
            "aenv-drive-018f3f6e7a4d7b2c8f192d5e3a4b6c7d"
        );
        assert_eq!(
            drive.mapper_name().unwrap(),
            "aenv-drive-018f3f6e7a4d7b2c8f192d5e3a4b6c7d-crypt"
        );
        assert!(thin_name("not-a-uuid").is_err());
        assert!(thin_name("018F3F6E-7A4D-7B2C-8F19-2D5E3A4B6C7D").is_err());
        assert!(thin_name("../../etc/passwd").is_err());
    }

    #[test]
    fn catalog_round_trip_and_validation() {
        let root = tempfile::tempdir().unwrap();
        let catalog = open_catalog_blocking(&catalog_path(root.path())).unwrap();
        init_blocking(&catalog).unwrap();
        put_row_blocking(&catalog, &sample_drive()).unwrap();

        let loaded = load_blocking(&catalog).unwrap();
        assert_eq!(loaded.drives.len(), 1);
        assert_eq!(loaded.drives[0].thin_id, 1);
        assert_eq!(loaded.drives[0].state, DriveState::Ready);
        assert_eq!(
            loaded.drives[0].allocation_stage,
            AllocationStage::Formatted
        );
        assert_eq!(
            loaded.drives[0].key.as_ref().unwrap().algorithm,
            "AES-256-GCM"
        );
    }

    #[test]
    fn duplicate_thin_ids_are_rejected() {
        let mut state = StateFile::default();
        state.drives.push(sample_drive());
        let mut second = state.drives[0].clone();
        second.id = "018f3f6e-7a4d-7b2c-8f19-2d5e3a4b6c7e".to_owned();
        state.drives.push(second);
        assert!(state.validate().is_err());
    }

    #[test]
    fn allocation_skips_used_ids_and_advances_monotonically() {
        let mut state = StateFile::default();
        state.drives.push(sample_drive());
        state.next_thin_id = 1;
        assert_eq!(state.allocate_thin_id().unwrap(), 2);
        assert_eq!(state.allocate_thin_id().unwrap(), 3);
    }

    #[test]
    fn owner_state_requires_lease() {
        let mut drive = sample_drive();
        drive.state = DriveState::Attached;
        drive.sandbox_id = Some("sandbox".to_owned());
        assert!(drive.validate().is_err());
        drive.lease_id = Some("lease".to_owned());
        assert!(drive.validate().is_ok());
    }
}
