use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use overlaybd::config::{ImageConfig, LayerConfig};
use overlaybd::layer_metadata::{read_overlaybd_layer_virtual_size, resolve_local_layer_path};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};
use uuid::Uuid;

use self::gc::{pin_objects, unpin_objects};
use crate::repository::backends::common::pending_layer_file_name;
use crate::repository::{
    BlobKey, BlobLocation, DocumentKey, LayerRole, Repository, RepositoryError,
};
use crate::snapshot::OverlaybdLayerRef;
use crate::types::ManagedLayer;

mod catalog;
pub(crate) mod gc;
pub use crate::types::VolumeMode;
pub use catalog::{VolumeAliasMove, VolumeCatalog, VolumeRecordPage};
pub use gc::{GcPins, StorageGcReport};

pub const DEFAULT_VOLUME_SIZE_MB: u64 = 64 * 1024;
pub const DEFAULT_VOLUME_PAGE_SIZE: usize = 100;
const BYTES_PER_MB: u64 = 1024 * 1024;

pub(crate) use crate::repository::is_valid_volume_component;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VolumePage {
    pub records: Vec<VolumeRecord>,
    pub next_token: Option<String>,
}

/// Terminal state of one volume compaction attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeCompactionState {
    /// The alias was moved to a new single-layer volume.
    Swapped,
    /// The alias moved between chain resolution and the CAS; the newly built
    /// volume was rolled back.
    Conflict,
    /// The alias target already has at most one layer; nothing to do.
    Noop,
}

/// Outcome of compacting the layer chain behind a volume alias.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeCompaction {
    pub state: VolumeCompactionState,
    /// Number of backing layers on the alias target before compaction.
    pub depth_before: usize,
    /// Total declared size of the target's layers before compaction.
    pub bytes_before: u64,
    /// Size of the merged layer after compaction (`0` unless `state` is
    /// `Swapped`).
    pub bytes_after: u64,
    /// Volume backing the alias after the attempt: the new volume id on
    /// `Swapped`, the winning target on `Conflict`, the unchanged target on
    /// `Noop`.
    pub target: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VolumeStatus {
    #[default]
    Ready,
    Uploading,
    Failed,
}

/// Publication state of a volume record relative to the durable store.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VolumePublishState {
    /// The record and all of its layers exist in the store.
    #[default]
    Published,
    /// The chain is sealed node-locally while the primary store is (or was)
    /// unavailable; the deferred publisher replays it later.
    Pending,
    /// The pending publication was dropped — the alias moved on or the caller
    /// chose to discard — and only the store-side parent chain survives.
    Discarded,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeRecord {
    pub id: String,
    pub name: String,
    pub mode: VolumeMode,
    pub size_mb: u64,
    pub status: VolumeStatus,
    pub reserved_by_sandbox_id: Option<String>,
    #[serde(skip)]
    pub backing_image_config: Option<PathBuf>,
    /// Repository-owned layers; the image config path is only a node-local cache.
    pub backing_layers: Vec<OverlaybdLayerRef>,
    pub read_only_mounts: Vec<String>,
    /// Whether store-level GC may delete this volume once no external alias
    /// targets it, it is not reserved, and the grace period has passed.
    /// Defaults to `false` so records written before this field existed keep
    /// the historical never-collected behaviour.
    #[serde(default)]
    pub gc_when_unaliased: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) deleting: bool,
    /// Volume this chain was cloned or published from, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_volume_id: Option<String>,
    /// Whether this record's chain is fully in the store or still local.
    #[serde(default)]
    pub publish_state: VolumePublishState,
}

impl VolumeRecord {
    pub(crate) fn mounted_by(&self, owner: &str) -> bool {
        self.reserved_by_sandbox_id.as_deref() == Some(owner)
            || self.read_only_mounts.iter().any(|entry| entry == owner)
    }

    pub(crate) fn replace_owner(&mut self, from: &str, to: Option<&str>) -> bool {
        let mut changed = false;
        if self.reserved_by_sandbox_id.as_deref() == Some(from) {
            self.reserved_by_sandbox_id = to.map(str::to_owned);
            changed = true;
        }
        if self.read_only_mounts.iter().any(|owner| owner == from) {
            self.read_only_mounts.retain(|owner| owner != from);
            if let Some(to) = to {
                if !self.read_only_mounts.iter().any(|owner| owner == to) {
                    self.read_only_mounts.push(to.to_owned());
                }
            }
            changed = true;
        }
        changed
    }

    pub(crate) fn validate_catalog_update(&self, next: &Self) -> Result<(), String> {
        if self.deleting {
            return Err(format!("volume '{}' is being deleted", self.id));
        }
        if self.name != next.name || self.mode != next.mode || self.size_mb != next.size_mb {
            return Err("volume identity fields cannot be changed".to_owned());
        }
        if self.backing_layers != next.backing_layers && self.status != VolumeStatus::Uploading {
            return Err(format!(
                "volume '{}' must enter uploading state before replacing its backing",
                self.id
            ));
        }
        if self.status == VolumeStatus::Failed && next.status == VolumeStatus::Ready {
            return Err(format!(
                "volume '{}' must enter uploading state before becoming ready",
                self.id
            ));
        }
        Ok(())
    }

    /// Builds the repository record for a compacted successor: same identity
    /// fields and GC opt-in as this volume, backed by exactly `layer`. The
    /// generated name uses only volume-component-safe characters so it can be
    /// claimed in the volume alias namespace.
    pub(crate) fn compacted_successor(&self, layer: OverlaybdLayerRef) -> Self {
        VolumeRecord {
            id: format!("vol_{}", Uuid::now_v7().simple()),
            name: format!("compact-{}", Uuid::now_v7().simple()),
            mode: self.mode,
            size_mb: self.size_mb,
            // The merged layer is uploaded after the record exists so a
            // concurrent sweep treats the in-progress compaction as a root.
            status: VolumeStatus::Uploading,
            reserved_by_sandbox_id: None,
            backing_image_config: None,
            backing_layers: vec![layer],
            read_only_mounts: Vec::new(),
            gc_when_unaliased: self.gc_when_unaliased,
            deleting: false,
            // The successor replaces this volume as the alias target; keep the
            // lineage so outage-mode chain walks and GC see the parent.
            parent_volume_id: Some(self.id.clone()),
            publish_state: VolumePublishState::Published,
        }
    }
}

fn current_local_backing(
    remote: &VolumeRecord,
    local: &HashMap<String, VolumeRecord>,
) -> Option<PathBuf> {
    local
        .get(&remote.id)
        .filter(|record| record.backing_layers == remote.backing_layers)
        .and_then(|record| record.backing_image_config.clone())
        .filter(|path| path.exists())
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum VolumeError {
    #[error("volume name must contain only letters, numbers, underscores, or hyphens")]
    InvalidName,
    #[error("volume name already exists: {0}")]
    NameConflict(String),
    #[error("volume not found: {0}")]
    NotFound(String),
    #[error("volume is reserved by sandbox {0}")]
    Reserved(String),
    #[error("volume is uploading and not usable: {0}")]
    Uploading(String),
    #[error("volume publication failed and is not usable: {0}")]
    Failed(String),
    #[error("fromVolume and image cannot be used together")]
    MultipleSources,
    #[error("volume size must be greater than zero")]
    InvalidSize,
    #[error("volume size exceeds the configured maximum of {max_size_mb} MiB")]
    SizeLimitExceeded { max_size_mb: u64 },
    #[error(
        "volume size {requested_mb} MiB does not match the source virtual size {source_bytes} bytes"
    )]
    SizeMismatch {
        requested_mb: u64,
        source_bytes: u64,
    },
    #[error(
        "source virtual size {virtual_size_bytes} bytes is not a whole number of MiB, which the volume size record requires"
    )]
    SourceSizeNotMiBAligned { virtual_size_bytes: u64 },
    #[error("sandbox cannot mount more than {max_count} volumes")]
    TooManyMountedVolumes { max_count: usize },
    #[error("source volume not found: {0}")]
    SourceNotFound(String),
    #[error("invalid volume next token")]
    InvalidNextToken,
    #[error("volume page limit must be greater than zero")]
    InvalidPageLimit,
    #[error("volume catalog storage failed: {0}")]
    Storage(String),
    #[error("invalid volume alias: {0}")]
    InvalidAlias(String),
    #[error("volume alias conflict: {alias} currently targets {current_target}")]
    AliasConflict {
        alias: String,
        current_target: String,
    },
    #[error("primary object store is unavailable: {0}")]
    StoreUnavailable(String),
    #[error("volume is waiting for pending layers: {0}")]
    PendingPublish(String),
}

#[derive(Clone)]
pub struct VolumeManager {
    records: Arc<RwLock<HashMap<String, VolumeRecord>>>,
    /// Host-local catalog for outage-created records, pending-publish
    /// manifests, and staged layer bytes. Never written to the store.
    local_root: PathBuf,
    /// Node identity recorded on local reservations so they can be told apart
    /// from store `reservedBySandboxId` entries at reconcile time.
    host_id: String,
    root: PathBuf,
    repository: Arc<dyn Repository>,
    pending_publish_lock: Arc<Mutex<()>>,
    limits: VolumeLimits,
}

/// Node-local volume data eviction policy. `max_local_data_bytes == 0`
/// disables eviction entirely (the historical behaviour of keeping every
/// materialized backing on disk).
#[derive(Clone, Copy, Debug)]
pub struct VolumeEviction {
    pub max_local_data_bytes: u64,
    pub interval: Duration,
}

/// Pending-publish record persisted at `<volumes root>/pending/<volume_id>.json`.
/// The JSON shape is contractual — the host-eviction code pins every digest
/// listed in `layers`, so do not add or rename fields.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPublishRecord {
    pub volume_id: String,
    pub parent_volume_id: Option<String>,
    /// Alias this chain must be promoted onto once the store returns.
    pub alias: Option<String>,
    /// CAS `expectedTarget` recorded at promote time.
    pub expected_target: Option<String>,
    /// Managed-layer digests of the sealed chain, including locally held
    /// ancestors the store may lack.
    pub layers: Vec<String>,
    #[serde(default)]
    pub created_at_unix_ms: u64,
}

/// Host-local reservation record persisted at
/// `<volumes root>/local/leases/<volume_id>.json` while the primary store is
/// unreachable. Reconciled into the store record when the backing publishes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalVolumeLease {
    owner: String,
    host_id: String,
}

#[derive(Clone, Copy, Debug)]
pub struct VolumeLimits {
    pub max_size_mb: u64,
    pub max_mounts: usize,
    pub eviction: VolumeEviction,
}

impl Default for VolumeLimits {
    fn default() -> Self {
        let config = crate::cfg::VolumeConfig::default();
        Self {
            max_size_mb: config.max_size_mb,
            max_mounts: config.max_volume_count,
            eviction: VolumeEviction {
                max_local_data_bytes: config.max_local_data_bytes,
                interval: Duration::from_secs(config.local_eviction_interval_secs.max(1)),
            },
        }
    }
}

impl VolumeManager {
    pub async fn open_with_repository(
        path: impl Into<std::path::PathBuf>,
        repository: Arc<dyn Repository>,
    ) -> anyhow::Result<Self> {
        Self::open_with_repository_and_limits(path, repository, VolumeLimits::default()).await
    }

    pub async fn open_with_repository_and_limits(
        path: impl Into<std::path::PathBuf>,
        repository: Arc<dyn Repository>,
        mut limits: VolumeLimits,
    ) -> anyhow::Result<Self> {
        let path = path.into();
        let root = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("volume catalog path has no parent"))?
            .to_path_buf();
        limits.max_mounts = limits.max_mounts.min(crate::cfg::MAX_VOLUME_MOUNTS);
        let local_root = root.join("local");
        let manager = Self {
            records: Arc::new(RwLock::new(HashMap::new())),
            local_root,
            host_id: local_host_id(),
            root,
            repository,
            pending_publish_lock: Arc::new(Mutex::new(())),
            limits,
        };
        manager.load_local_records().await;
        if manager.limits.eviction.max_local_data_bytes > 0 {
            // `tokio::time::interval` panics on a zero period; callers clamp
            // both the config default and explicit limits to one second. The
            // task is detached: dropping its handle does not stop the sweeper.
            let period = manager.limits.eviction.interval.max(Duration::from_secs(1));
            let sweeper = manager.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(period);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // The first tick completes immediately; sweep on the interval
                // instead of while startup recovery is still running.
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    match sweeper.evict_local_data().await {
                        Ok(0) => {}
                        Ok(freed) => debug!(bytes = freed, "reclaimed node-local volume data"),
                        Err(error) => {
                            warn!(%error, "node-local volume data eviction sweep failed")
                        }
                    }
                }
            });
        }
        Ok(manager)
    }

    /// Loads host-local volume records written during a store outage so
    /// pending volumes survive daemon restarts.
    async fn load_local_records(&self) {
        let records_dir = self.local_records_dir();
        let mut entries = match tokio::fs::read_dir(&records_dir).await {
            Ok(entries) => entries,
            Err(_) => return, // No local catalog yet.
        };
        let mut loaded = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".image.json"))
            {
                continue;
            }
            if path.extension() != Some(std::ffi::OsStr::new("json")) {
                continue;
            }
            match tokio::fs::read(&path).await {
                Ok(bytes) => match serde_json::from_slice::<VolumeRecord>(&bytes) {
                    Ok(record) => loaded.push(record),
                    Err(error) => warn!(
                        %error,
                        path = %path.display(),
                        "skipping unreadable local volume record"
                    ),
                },
                Err(error) => warn!(
                    %error,
                    path = %path.display(),
                    "skipping unreadable local volume record"
                ),
            }
        }
        if loaded.is_empty() {
            return;
        }
        let mut records = self.records.write().await;
        for record in loaded {
            records.insert(record.id.clone(), record);
        }
    }

    /// Host-local pending-publish records written while the primary store is
    /// unavailable. The directory may not exist yet; readers treat that as
    /// zero records.
    pub fn pending_dir(&self) -> PathBuf {
        self.root.join("pending")
    }

    pub fn limits(&self) -> VolumeLimits {
        self.limits
    }

    /// Returns the repository backing this manager.
    pub fn repository(&self) -> Arc<dyn Repository> {
        Arc::clone(&self.repository)
    }

    /// Objects this host holds that a store sweep must not delete: every
    /// pending publication's volume, its parent, and its staged managed-layer
    /// digests. Partially uploaded pending layers are otherwise invisible to
    /// the store's live set until the deferred publisher finishes.
    pub async fn gc_pins(&self) -> GcPins {
        let mut pins = GcPins::default();
        let pending_dir = self.pending_dir();
        let mut entries = match tokio::fs::read_dir(&pending_dir).await {
            Ok(entries) => entries,
            Err(_) => return pins,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension() != Some(std::ffi::OsStr::new("json")) {
                continue;
            }
            let Some(pending) = self.read_json_file::<PendingPublishRecord>(&path).await else {
                continue;
            };
            pins.volume_ids.push(pending.volume_id);
            if let Some(parent) = pending.parent_volume_id {
                pins.volume_ids.push(parent);
            }
            pins.layer_digests.extend(pending.layers);
        }
        pins
    }

    /// Resolves `reference` to a record. Resolution order:
    /// 1. Host-local records (pending publish state, outage-created volumes).
    /// 2. The store via `get_volume` — handles IDs and unique names on healthy
    ///    backends.
    /// 3. On `StoreUnavailable` only: walk the mirror's alias and record
    ///    versions and return the newest chain whose managed layers are all
    ///    present — including ancestors that live only in this host's local
    ///    catalog.
    pub async fn get(&self, reference: &str) -> Result<VolumeRecord, VolumeError> {
        if !self.primary_unavailable() {
            self.publish_pending_publications().await;
        }
        if let Some(record) = self.local_record(reference).await {
            return Ok(record);
        }
        match self.repository.get_volume(reference).await {
            Ok(Some(mut record)) => {
                validate_volume_id(&record.id)?;
                let local = self.records.read().await;
                record.backing_image_config = current_local_backing(&record, &local);
                Ok(record)
            }
            Ok(None) => Err(VolumeError::NotFound(reference.to_owned())),
            Err(error) => {
                let error = repository_error(error);
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    if let Some(record) = self.resolve_outage_head(reference).await? {
                        return Ok(record);
                    }
                }
                Err(error)
            }
        }
    }

    /// Host-local record lookup by ID or name, among records this host wrote
    /// during an outage and has not finished reconciling.
    async fn local_record(&self, reference: &str) -> Option<VolumeRecord> {
        let records = self.records.read().await;
        records
            .values()
            .find(|record| record.id == reference || record.name == reference)
            .filter(|record| {
                // Local record files shadow the store copy while anything
                // host-local remains: pending publication, a promotion intent,
                // or a reservation recorded during an outage.
                self.local_volume_record_path(&record.id).exists()
                    || record.publish_state != VolumePublishState::Published
                    || self.pending_record_path(&record.id).exists()
                    || self.local_lease_path(&record.id).exists()
            })
            .cloned()
            .map(|mut record| {
                let image_config = self.local_volume_image_config_path(&record.id);
                record.backing_image_config = if image_config.exists() {
                    Some(image_config)
                } else {
                    // Never hand a caller a path a cache sweep already removed.
                    record.backing_image_config.filter(|path| path.exists())
                };
                record
            })
    }

    /// Outage-mode reference resolution against the versioned mirror.
    ///
    /// `reference` may be a head alias or a volume ID/name. Returns the newest
    /// usable head: alias versions are walked newest→oldest and, for each, the
    /// newest complete record version across the union of store and host-local
    /// ancestors wins. A chain is complete when its record exists and every
    /// managed layer digest resolves — locally staged pending bytes count as
    /// present.
    async fn resolve_outage_head(
        &self,
        reference: &str,
    ) -> Result<Option<VolumeRecord>, VolumeError> {
        if is_valid_volume_component(reference) {
            if let Some(volume_id) = self.local_pending_head(reference).await {
                if let Some(record) = self.resolve_outage_record(&volume_id).await? {
                    return Ok(Some(record));
                }
            }
            let alias_versions = self
                .repository
                .mirrored_document_versions(DocumentKey::VolumeAlias(reference.to_owned()))
                .await
                .map_err(repository_error)?;
            for alias_version in &alias_versions {
                let target: String = match serde_json::from_slice(&alias_version.data) {
                    Ok(target) => target,
                    Err(_) => continue, // Corrupt mirror version; try older.
                };
                if let Some(record) = self.resolve_outage_record(&target).await? {
                    return Ok(Some(record));
                }
            }
        }
        self.resolve_outage_record(reference).await
    }

    /// Newest complete record for `volume_id`, preferring this host's pending
    /// copy over mirror versions, then mirror record versions newest→oldest
    /// filtered by managed-layer completeness.
    async fn resolve_outage_record(
        &self,
        volume_id: &str,
    ) -> Result<Option<VolumeRecord>, VolumeError> {
        // Mirror keys are derived from the reference, so reject anything that
        // is not a single path component before building one.
        if !is_valid_volume_component(volume_id) {
            return Ok(None);
        }
        if let Some(record) = self.local_record(volume_id).await {
            if record.publish_state == VolumePublishState::Pending
                && !self.volume_chain_complete(&record).await?
            {
                return Ok(None);
            }
            return Ok(Some(record));
        }
        let record_versions = self
            .repository
            .mirrored_document_versions(DocumentKey::VolumeRecord(volume_id.to_owned()))
            .await
            .map_err(repository_error)?;
        for version in &record_versions {
            let mut record: VolumeRecord = match serde_json::from_slice(&version.data) {
                Ok(record) => record,
                Err(_) => continue,
            };
            if !self.volume_chain_complete(&record).await? {
                continue;
            }
            let local = self.records.read().await;
            record.backing_image_config = current_local_backing(&record, &local);
            drop(local);
            return Ok(Some(record));
        }
        Ok(None)
    }

    /// Every managed layer digest in `record`'s chain resolves: the store has
    /// it or this host staged it locally while sealing during the outage.
    async fn volume_chain_complete(&self, record: &VolumeRecord) -> Result<bool, VolumeError> {
        for layer in &record.backing_layers {
            let OverlaybdLayerRef::Managed(layer) = layer else {
                continue; // External layers resolve at pull time, not here.
            };
            if self.local_managed_layer_present(&layer.digest).await {
                continue;
            }
            if !self
                .repository
                .has_blob(&BlobKey::Layer {
                    digest: layer.digest.clone(),
                    role: LayerRole::Rootfs,
                })
                .await
                .map_err(repository_error)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn local_managed_layer_present(&self, digest: &str) -> bool {
        let file_name = pending_layer_file_name(digest);
        let pending = self.pending_dir();
        let mut entries = match tokio::fs::read_dir(pending).await {
            Ok(entries) => entries,
            Err(_) => return false,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry
                .file_type()
                .await
                .is_ok_and(|file_type| file_type.is_dir())
                && entry.path().join(&file_name).exists()
            {
                return true;
            }
        }
        false
    }

    pub async fn list_page(
        &self,
        next_token: Option<&str>,
        limit: usize,
    ) -> Result<VolumePage, VolumeError> {
        if limit == 0 {
            return Err(VolumeError::InvalidPageLimit);
        }
        let after_volume_id = next_token.map(decode_volume_cursor).transpose()?;
        let mut page = self
            .repository
            .list_volumes_page(after_volume_id.as_deref(), limit)
            .await
            .map_err(repository_error)?;
        let local = self.records.read().await;
        for record in &mut page.records {
            validate_volume_id(&record.id)?;
            record.backing_image_config = current_local_backing(record, &local);
        }
        Ok(VolumePage {
            records: page.records,
            next_token: page.next_volume_id.map(encode_volume_cursor),
        })
    }

    pub fn data_dir(&self, volume_id: &str) -> PathBuf {
        self.root.join("data").join(volume_id)
    }

    pub async fn materialize_backing(&self, reference: &str) -> Result<VolumeRecord, VolumeError> {
        let mut record = self.get(reference).await?;
        if record.backing_layers.is_empty() {
            // Nothing can be re-materialized for an empty chain: the node-local
            // backing *is* the volume. Keep a live path, but never advertise a
            // stale one; callers then fail with a clear "no backing image"
            // instead of launching against a file that no longer exists.
            record.backing_image_config = record.backing_image_config.filter(|path| path.exists());
            return Ok(record);
        }
        if record
            .backing_image_config
            .as_ref()
            .is_some_and(|path| path.exists())
        {
            return Ok(record);
        }
        let destination = self.data_dir(&record.id).join("image.json");
        // Pending records keep staged layer bytes under the host-local dir;
        // bind them into the runnable config instead of the store URL.
        let local_dir = (record.publish_state != VolumePublishState::Published)
            .then(|| self.local_volume_layer_dir(&record.id));
        debug!(
            volume_id = %record.id,
            layer_count = record.backing_layers.len(),
            "materializing volume backing"
        );
        let path = crate::repository::materialize_volume_backing_with_local(
            self.repository.as_ref(),
            &record.backing_layers,
            &destination,
            local_dir.as_deref(),
        )
        .await
        .map_err(repository_error)?;
        debug!(
            volume_id = %record.id,
            path = %path.display(),
            "volume backing materialized"
        );
        record.backing_image_config = Some(path);
        self.cache_record(record.clone()).await;
        Ok(record)
    }

    /// Evicts node-local volume data under `<root>/data/` until it fits within
    /// [`VolumeEviction::max_local_data_bytes`], least recently modified first.
    ///
    /// Eviction is a cache operation: committed backings are re-materialized
    /// from the repository on their next use. Data that this host cannot
    /// re-fetch is pinned instead:
    ///
    /// * volumes with a local reservation, read-only mount, or in-flight
    ///   publication,
    /// * volumes created on this host whose backing has not been published yet
    ///   (`backing_layers` is empty),
    /// * volumes named by a pending publication record under `<root>/pending/`
    ///   together with their parent, and
    /// * any directory holding a layer file named by a pending record's
    ///   `layers` digests.
    ///
    /// Returns the number of bytes freed. The budget is soft: bytes held by
    /// pinned directories still count, so the sweep can end above it.
    ///
    /// [`VolumeManager::open_with_repository_and_limits`] starts a background
    /// task that runs this sweep every [`VolumeEviction::interval`]; the
    /// interval sweep is the only automatic trigger, so callers that need a
    /// sweep sooner call this directly.
    pub async fn evict_local_data(&self) -> Result<u64, VolumeError> {
        let budget = self.limits.eviction.max_local_data_bytes;
        if budget == 0 {
            return Ok(0);
        }
        let pinned = self.pinned_local_volumes().await;
        let data_root = self.root.join("data");
        let mut entries = match tokio::fs::read_dir(&data_root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(VolumeError::Storage(error.to_string())),
        };
        let mut candidates = Vec::new();
        let mut total = 0u64;
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    warn!(
                        path = %data_root.display(),
                        %error,
                        "failed to enumerate node-local volume data"
                    );
                    break;
                }
            };
            let file_type = match entry.file_type().await {
                Ok(file_type) => file_type,
                Err(error) => {
                    warn!(
                        path = %entry.path().display(),
                        %error,
                        "failed to inspect node-local volume data"
                    );
                    continue;
                }
            };
            if !file_type.is_dir() {
                continue;
            }
            let modified = entry
                .metadata()
                .await
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            let (size, holds_pinned_layer) =
                local_data_size(&entry.path(), &pinned.layer_files).await;
            total = total.saturating_add(size);
            let volume_id = entry.file_name().to_string_lossy().into_owned();
            if pinned.volume_ids.contains(&volume_id) || holds_pinned_layer {
                continue;
            }
            candidates.push(LocalDataCandidate {
                volume_id,
                path: entry.path(),
                size,
                modified,
            });
        }
        // Oldest first; entries without a readable mtime sort as oldest.
        candidates.sort_by_key(|candidate| candidate.modified);

        let mut freed = 0u64;
        for candidate in candidates {
            if total <= budget {
                break;
            }
            let reclaimed = self.evict_local_data_candidate(&candidate).await;
            total = total.saturating_sub(reclaimed);
            freed = freed.saturating_add(reclaimed);
        }
        if freed > 0 {
            info!(
                budget_bytes = budget,
                resident_bytes = total,
                freed_bytes = freed,
                "evicted node-local volume data"
            );
        } else {
            debug!(
                budget_bytes = budget,
                resident_bytes = total,
                "node-local volume data within budget"
            );
        }
        Ok(freed)
    }

    /// Whether a volume's node-local data must survive the sweep right now.
    /// Read from the shared in-memory catalog so a reservation made after the
    /// sweep snapshot is honored.
    async fn local_volume_data_pinned(&self, volume_id: &str) -> bool {
        self.records
            .read()
            .await
            .get(volume_id)
            .is_some_and(|record| {
                record.reserved_by_sandbox_id.is_some()
                    || !record.read_only_mounts.is_empty()
                    || record.status == VolumeStatus::Uploading
                    || record.publish_state != VolumePublishState::Published
                    || record.backing_layers.is_empty()
            })
    }

    /// Removes one candidate's node-local data unless the pre-delete recheck
    /// finds it pinned (a create may have reserved and materialized the volume
    /// after the sweep snapshot was taken). Returns the bytes no longer
    /// resident; a candidate already gone also counts as reclaimed.
    async fn evict_local_data_candidate(&self, candidate: &LocalDataCandidate) -> u64 {
        if self.local_volume_data_pinned(&candidate.volume_id).await {
            return 0;
        }
        match tokio::fs::remove_dir_all(&candidate.path).await {
            Ok(()) => {
                self.forget_local_backing(&candidate.volume_id, &candidate.path)
                    .await;
                debug!(
                    volume_id = %candidate.volume_id,
                    bytes = candidate.size,
                    "evicted node-local volume data"
                );
                candidate.size
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => candidate.size,
            Err(error) => {
                warn!(
                    volume_id = %candidate.volume_id,
                    path = %candidate.path.display(),
                    %error,
                    "failed to evict node-local volume data"
                );
                0
            }
        }
    }

    /// Collects the volume ids and layer file names whose node-local data must
    /// survive a sweep.
    async fn pinned_local_volumes(&self) -> PinnedLocalVolumes {
        let mut pinned = PinnedLocalVolumes::default();
        {
            let records = self.records.read().await;
            for (volume_id, record) in records.iter() {
                if record.reserved_by_sandbox_id.is_some()
                    || !record.read_only_mounts.is_empty()
                    || record.status == VolumeStatus::Uploading
                    || record.backing_layers.is_empty()
                {
                    pinned.volume_ids.insert(volume_id.clone());
                }
            }
        }
        let pending_root = self.root.join("pending");
        let mut entries = match tokio::fs::read_dir(&pending_root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return pinned,
            Err(error) => {
                warn!(
                    path = %pending_root.display(),
                    %error,
                    "failed to enumerate pending volume records"
                );
                return pinned;
            }
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    warn!(
                        path = %pending_root.display(),
                        %error,
                        "failed to enumerate pending volume records"
                    );
                    break;
                }
            };
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            match self.read_json_file::<PendingPublishRecord>(&path).await {
                Some(record) => {
                    // Pending layers are pinned because eviction maps a layer
                    // digest to the local file holding its bytes: the pending
                    // volume's directory carries them, and its parent's does
                    // too for the layers it was built from.
                    pinned.volume_ids.insert(record.volume_id);
                    if let Some(parent_volume_id) = record.parent_volume_id {
                        pinned.volume_ids.insert(parent_volume_id);
                    }
                    for digest in record.layers {
                        pinned.layer_files.insert(pending_layer_file_name(&digest));
                    }
                }
                None => pin_local_data_by_stem(&mut pinned.volume_ids, &path),
            }
        }
        pinned
    }

    /// Drops a volume's cached record when its materialized backing lived in
    /// the evicted directory, so the next use re-fetches it from the
    /// repository instead of trusting the stale local path.
    async fn forget_local_backing(&self, volume_id: &str, directory: &Path) {
        let stale = self
            .records
            .read()
            .await
            .get(volume_id)
            .is_some_and(|record| {
                record
                    .backing_image_config
                    .as_deref()
                    .is_some_and(|path| path.starts_with(directory))
            });
        if stale {
            self.records.write().await.remove(volume_id);
        }
    }

    /// Merges the layer chain behind `alias` into a single managed layer,
    /// publishes a successor volume backed by it, and CAS-moves the alias to
    /// that volume.
    ///
    /// The pre-existing chain is never modified: the merged layer is new, and
    /// its ancestors are reclaimed by store garbage collection once no live
    /// record references them. A lost compare-and-swap rolls the successor
    /// record back and reports the winning target.
    pub async fn compact(&self, alias: &str) -> Result<VolumeCompaction, VolumeError> {
        validate_alias(alias)?;
        if self.primary_unavailable() {
            return Err(VolumeError::StoreUnavailable(
                "volume compaction requires primary object storage".to_owned(),
            ));
        }
        let target_bytes = self
            .repository
            .get_document(DocumentKey::VolumeAlias(alias.to_owned()))
            .await
            .map_err(repository_error)?
            .ok_or_else(|| VolumeError::NotFound(alias.to_owned()))?;
        let target: String = serde_json::from_slice(&target_bytes)
            .map_err(|error| VolumeError::Storage(format!("parse volume alias: {error}")))?;
        validate_volume_id(&target)?;
        let record = self.get(&target).await?;
        let depth_before = record.backing_layers.len();
        let bytes_before: u64 = record
            .backing_layers
            .iter()
            .map(|layer| match layer {
                OverlaybdLayerRef::Managed(managed) => managed.size,
                OverlaybdLayerRef::External(external) => external.size,
            })
            .sum();
        if depth_before <= 1 {
            return Ok(VolumeCompaction {
                state: VolumeCompactionState::Noop,
                depth_before,
                bytes_before,
                bytes_after: 0,
                target: Some(record.id),
            });
        }
        match record.status {
            VolumeStatus::Uploading => return Err(VolumeError::Uploading(record.id.clone())),
            VolumeStatus::Failed => return Err(VolumeError::Failed(record.id.clone())),
            VolumeStatus::Ready => {}
        }
        if record.publish_state != VolumePublishState::Published {
            return Err(VolumeError::PendingPublish(format!(
                "volume '{}' is not in the shared store",
                record.id
            )));
        }

        let scratch = self.data_dir(&format!("compact-{}", Uuid::now_v7().simple()));
        tokio::fs::create_dir_all(&scratch)
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;
        let result = self
            .compact_record(alias, &record, depth_before, bytes_before, &scratch)
            .await;
        if let Err(error) = tokio::fs::remove_dir_all(&scratch).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    path = %scratch.display(),
                    %error,
                    "failed to clean volume compaction scratch dir"
                );
            }
        }
        result
    }

    async fn compact_record(
        &self,
        alias: &str,
        record: &VolumeRecord,
        depth_before: usize,
        bytes_before: u64,
        scratch: &Path,
    ) -> Result<VolumeCompaction, VolumeError> {
        let mut layers = Vec::with_capacity(depth_before);
        for (index, layer) in record.backing_layers.iter().enumerate() {
            let OverlaybdLayerRef::Managed(managed) = layer else {
                return Err(VolumeError::Storage(
                    "compaction of external volume layers is unsupported".to_owned(),
                ));
            };
            let key = BlobKey::Layer {
                digest: managed.digest.clone(),
                role: LayerRole::Rootfs,
            };
            let path = match self
                .repository
                .locate_blob(&key)
                .map_err(repository_error)?
            {
                BlobLocation::Local(path) if path.exists() => path,
                _ => {
                    let destination = scratch.join(format!("{index}.commit"));
                    self.repository
                        .fetch_blob(&key, &destination)
                        .await
                        .map_err(repository_error)?;
                    destination
                }
            };
            layers.push(LayerConfig {
                file: path.display().to_string(),
                ..LayerConfig::default()
            });
        }

        let output = scratch.join("compacted.commit");
        let mode = crate::overlaybd::OverlaybdCompactOutput::from_publish_compression_config(
            &self.repository.publish_policy().compression,
        );
        let merged_path = crate::overlaybd::compact_layers(&layers, &output, mode)
            .await
            .map_err(|error| VolumeError::Storage(format!("compact volume layers: {error:#}")))?
            .ok_or_else(|| {
                VolumeError::Storage(format!(
                    "volume '{}' compaction produced no output",
                    record.id
                ))
            })?;
        let prepared =
            crate::snapshot::recontainerize::prepare_layer_upload(&merged_path, mode, None)
                .await
                .map_err(repository_error)?;
        let merged = ManagedLayer {
            digest: prepared.digest().to_owned(),
            size: prepared.size(),
            uuid: None,
        };
        let successor = record.compacted_successor(OverlaybdLayerRef::Managed(merged.clone()));
        let pin = vec![merged.digest.clone()];
        pin_objects(
            self.repository.as_ref(),
            &successor.id,
            Some(&record.id),
            &pin,
        )
        .await
        .map_err(repository_error)?;

        let outcome = async {
            self.repository
                .create_volume(successor.clone())
                .await
                .map_err(repository_error)?;
            self.repository
                .upload_managed_layer(&merged.digest, prepared.path())
                .await
                .map_err(repository_error)?;
            let mut ready = successor.clone();
            ready.status = VolumeStatus::Ready;
            self.repository
                .put_volume(ready)
                .await
                .map_err(repository_error)?;
            match catalog::promote_alias(
                self.repository.as_ref(),
                alias,
                &successor.id,
                Some(&record.id),
            )
            .await
            .map_err(repository_error)?
            {
                VolumeAliasMove::Promoted => Ok(VolumeCompaction {
                    state: VolumeCompactionState::Swapped,
                    depth_before,
                    bytes_before,
                    bytes_after: merged.size,
                    target: Some(successor.id.clone()),
                }),
                VolumeAliasMove::Conflict { current_target } => {
                    warn!(
                        volume_id = %successor.id,
                        alias = %alias,
                        current_target = %current_target,
                        "compaction lost the alias CAS; rolling back the successor"
                    );
                    if let Err(error) = self.repository.delete_volume(&successor.id).await {
                        warn!(
                            volume_id = %successor.id,
                            %error,
                            "failed to roll back compacted volume after alias conflict"
                        );
                    }
                    Ok(VolumeCompaction {
                        state: VolumeCompactionState::Conflict,
                        depth_before,
                        bytes_before,
                        bytes_after: 0,
                        target: (!current_target.is_empty()).then_some(current_target),
                    })
                }
            }
        }
        .await;
        if let Err(error) = unpin_objects(self.repository.as_ref(), &successor.id).await {
            warn!(
                volume_id = %successor.id,
                %error,
                "failed to remove compaction pin"
            );
        }
        if outcome.is_err() {
            // The merged layer may be partially uploaded; the record exists
            // only when create_volume succeeded. Never leave an Uploading
            // record that would root garbage forever.
            if let Err(error) = self.repository.delete_volume(&successor.id).await {
                debug!(
                    volume_id = %successor.id,
                    %error,
                    "no compacted successor record to roll back"
                );
            }
        }
        outcome
    }

    pub async fn create(
        &self,
        name: String,
        mode: VolumeMode,
        from_volume: Option<String>,
        source_config: Option<PathBuf>,
        size_mb: u64,
    ) -> Result<VolumeRecord, VolumeError> {
        self.create_with_options(name, mode, from_volume, source_config, Some(size_mb), false)
            .await
    }

    /// Creates a volume like [`VolumeManager::create`], additionally carrying
    /// the `gc_when_unaliased` opt-in persisted on the volume record.
    ///
    /// `size_mb` is required for empty volumes and forks, and optional for
    /// image sources: `None` adopts the image's own virtual size.
    pub async fn create_with_options(
        &self,
        name: String,
        mode: VolumeMode,
        from_volume: Option<String>,
        source_config: Option<PathBuf>,
        size_mb: Option<u64>,
        gc_when_unaliased: bool,
    ) -> Result<VolumeRecord, VolumeError> {
        self.create_with_source_owner(
            name,
            mode,
            from_volume.map(|reference| (reference, None)),
            source_config,
            size_mb,
            None,
            gc_when_unaliased,
        )
        .await
    }

    /// Creates a private writable child without publishing its unchanged backing first.
    /// The caller holds a read lease on the immutable seed until this child is released.
    pub(crate) async fn create_build_cache(
        &self,
        name: String,
        seed: Option<String>,
        size_mb: u64,
        owner: &str,
    ) -> Result<VolumeRecord, VolumeError> {
        self.create_with_source_owner(
            name,
            VolumeMode::Exclusive,
            seed.map(|id| (id, None)),
            None,
            Some(size_mb),
            Some(owner),
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_with_source_owner(
        &self,
        name: String,
        mode: VolumeMode,
        from_volume: Option<(String, Option<&str>)>,
        source_config: Option<PathBuf>,
        size_mb: Option<u64>,
        reserved_owner: Option<&str>,
        gc_when_unaliased: bool,
    ) -> Result<VolumeRecord, VolumeError> {
        validate_name(&name)?;
        if size_mb == Some(0) {
            return Err(VolumeError::InvalidSize);
        }
        if size_mb.is_some_and(|requested_mb| requested_mb > self.limits.max_size_mb) {
            return Err(VolumeError::SizeLimitExceeded {
                max_size_mb: self.limits.max_size_mb,
            });
        }
        if from_volume.is_some() && source_config.is_some() {
            return Err(VolumeError::MultipleSources);
        }
        match self.get(&name).await {
            Ok(_) => return Err(VolumeError::NameConflict(name)),
            // NotFound means the name is free; StoreUnavailable means the
            // catalog can't be checked — local create proceeds and the
            // deferred publisher resolves conflicts on recovery.
            Err(VolumeError::NotFound(_) | VolumeError::StoreUnavailable(_)) => {}
            Err(error) => return Err(error),
        }

        // An image source pins the record to the image's real device size.
        // The mount opens the device at the recorded size, so a record that
        // disagrees with its backing image is unusable.
        let size_mb = match source_config.as_deref() {
            Some(config) => match source_virtual_size_bytes(config).await {
                Some(virtual_size_bytes) => resolve_image_size_mb(size_mb, virtual_size_bytes)?,
                None => {
                    warn!(
                        config = %config.display(),
                        "overlaybd source has no layer materialized on this node; the recorded size cannot be checked against the image"
                    );
                    size_mb.unwrap_or(DEFAULT_VOLUME_SIZE_MB)
                }
            },
            None => size_mb.unwrap_or(DEFAULT_VOLUME_SIZE_MB),
        };
        if size_mb == 0 {
            return Err(VolumeError::InvalidSize);
        }
        if size_mb > self.limits.max_size_mb {
            return Err(VolumeError::SizeLimitExceeded {
                max_size_mb: self.limits.max_size_mb,
            });
        }

        let id = format!("vol_{}", Uuid::now_v7().simple());
        debug!(
            volume_id = %id,
            mode = ?mode,
            size_mb,
            "creating volume"
        );
        let mut backing_layers = Vec::new();
        let mut parent_volume_id = None;
        let backing_image_config = if let Some((reference, source_owner)) = from_volume {
            let mut parent = match self.get(&reference).await {
                Ok(parent) => parent,
                Err(VolumeError::NotFound(_)) => {
                    return Err(VolumeError::SourceNotFound(reference))
                }
                Err(error) => return Err(error),
            };
            match parent.status {
                VolumeStatus::Uploading => return Err(VolumeError::Uploading(parent.id.clone())),
                VolumeStatus::Failed => return Err(VolumeError::Failed(parent.id.clone())),
                VolumeStatus::Ready => {}
            }
            if let Some(owner) = parent.reserved_by_sandbox_id.as_deref() {
                if source_owner != Some(owner) {
                    return Err(VolumeError::Reserved(owner.to_owned()));
                }
            }
            if parent.size_mb != size_mb {
                return Err(VolumeError::SizeMismatch {
                    requested_mb: size_mb,
                    source_bytes: parent.size_mb.saturating_mul(BYTES_PER_MB),
                });
            }
            parent_volume_id = Some(parent.id.clone());
            if parent.publish_state == VolumePublishState::Published
                && parent.reserved_by_sandbox_id.is_none()
                && !parent.backing_layers.is_empty()
            {
                // Committed layers are immutable and repository-owned. Materializing
                // the child on mount preserves their descriptors without copying or
                // republishing the parent's local files. Reserved or pending parents
                // still need the local clone below — pending parents because their
                // digests may not exist in the store yet.
                backing_layers = parent.backing_layers;
                None
            } else {
                if parent.backing_image_config.is_none() && !parent.backing_layers.is_empty() {
                    parent = self.materialize_backing(&parent.id).await?;
                }
                match parent.backing_image_config.as_ref() {
                    Some(path) => Some(self.create_child_backing(&id, path).await?),
                    None => None,
                }
            }
        } else if let Some(source_config) = source_config {
            Some(self.create_child_backing(&id, &source_config).await?)
        } else {
            Some(self.create_empty_backing(&id, size_mb).await?)
        };

        let mut record = VolumeRecord {
            id,
            name,
            mode,
            size_mb,
            status: VolumeStatus::Ready,
            reserved_by_sandbox_id: reserved_owner.map(str::to_owned),
            backing_image_config,
            backing_layers,
            read_only_mounts: Vec::new(),
            gc_when_unaliased,
            deleting: false,
            parent_volume_id,
            publish_state: VolumePublishState::Published,
        };
        let create_result = async {
            if reserved_owner.is_none() {
                self.publish_backing(&mut record).await?;
            }
            self.repository
                .create_volume(record.clone())
                .await
                .map_err(repository_error)?;
            self.cache_record(record.clone()).await;
            Ok(())
        }
        .await;
        if let Err(error) = create_result {
            if matches!(error, VolumeError::StoreUnavailable(_)) {
                // Outage create: keep the volume host-local with `pending`
                // publish state; the deferred publisher reconciles it.
                record.reserved_by_sandbox_id = reserved_owner.map(str::to_owned);
                self.seal_pending_record(&mut record, None, None).await?;
                info!(
                    volume_id = %record.id,
                    mode = ?record.mode,
                    size_mb = record.size_mb,
                    "volume created locally (primary store unavailable)"
                );
                return Ok(record);
            }
            if let Some(config) = record.backing_image_config.as_ref() {
                if let Some(directory) = config.parent() {
                    let _ = tokio::fs::remove_dir_all(directory).await;
                }
            }
            return Err(error);
        }
        info!(
            volume_id = %record.id,
            mode = ?record.mode,
            size_mb = record.size_mb,
            "volume created"
        );
        Ok(record)
    }

    pub async fn delete(&self, reference: &str) -> Result<(), VolumeError> {
        let mut record = self.get(reference).await?;
        if let Some(owner) = record.reserved_by_sandbox_id.as_deref() {
            return Err(VolumeError::Reserved(owner.to_owned()));
        }
        if let Some(owner) = record.read_only_mounts.first() {
            return Err(VolumeError::Reserved(owner.clone()));
        }
        if record.publish_state == VolumePublishState::Pending {
            // Never reached the store: dropping the staged delta and marking
            // the local record discarded is the whole delete.
            self.discard_pending_volume(&mut record).await?;
            info!(volume_id = %record.id, "pending volume discarded");
            return Ok(());
        }
        if record.publish_state == VolumePublishState::Discarded {
            self.remove_local_volume(&record.id).await?;
            info!(volume_id = %record.id, "discarded volume record removed");
            return Ok(());
        }
        debug!(volume_id = %record.id, "deleting volume");
        self.repository
            .delete_volume(&record.id)
            .await
            .map_err(repository_error)?;
        let backing_directory = self.data_dir(&record.id);
        self.records.write().await.remove(&record.id);
        if let Err(error) = tokio::fs::remove_dir_all(&backing_directory).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    volume_id = %record.id,
                    path = %backing_directory.display(),
                    %error,
                    "failed to clean deleted volume's node-local backing"
                );
            }
        }
        info!(volume_id = %record.id, "volume deleted");
        Ok(())
    }

    pub(crate) async fn create_child_for_owner(
        &self,
        reference: &str,
        name: String,
        mode: VolumeMode,
        size_mb: u64,
        source_owner: &str,
        child_owner: &str,
    ) -> Result<VolumeRecord, VolumeError> {
        self.create_with_source_owner(
            name,
            mode,
            Some((reference.to_owned(), Some(source_owner))),
            None,
            Some(size_mb),
            Some(child_owner),
            false,
        )
        .await
    }

    pub(crate) async fn create_from_snapshot(
        &self,
        name: String,
        mode: VolumeMode,
        size_mb: u64,
        backing_layers: Vec<OverlaybdLayerRef>,
    ) -> Result<VolumeRecord, VolumeError> {
        validate_name(&name)?;
        if size_mb == 0 || backing_layers.is_empty() {
            return Err(VolumeError::InvalidSize);
        }
        if size_mb > self.limits.max_size_mb {
            return Err(VolumeError::SizeLimitExceeded {
                max_size_mb: self.limits.max_size_mb,
            });
        }
        match self.get(&name).await {
            Ok(_) => return Err(VolumeError::NameConflict(name)),
            Err(VolumeError::NotFound(_) | VolumeError::StoreUnavailable(_)) => {}
            Err(error) => return Err(error),
        }

        let record = VolumeRecord {
            id: format!("vol_{}", Uuid::now_v7().simple()),
            name,
            mode,
            size_mb,
            status: VolumeStatus::Ready,
            reserved_by_sandbox_id: None,
            backing_image_config: None,
            backing_layers,
            read_only_mounts: Vec::new(),
            gc_when_unaliased: false,
            deleting: false,
            parent_volume_id: None,
            publish_state: VolumePublishState::Published,
        };
        debug!(
            volume_id = %record.id,
            mode = ?record.mode,
            size_mb = record.size_mb,
            "creating volume from snapshot"
        );
        self.repository
            .create_volume(record.clone())
            .await
            .map_err(repository_error)?;
        self.cache_record(record.clone()).await;
        info!(
            volume_id = %record.id,
            mode = ?record.mode,
            size_mb = record.size_mb,
            "volume created from snapshot"
        );
        Ok(record)
    }

    pub(crate) async fn snapshot_volume_state(
        &self,
        reference: &str,
    ) -> Result<VolumeRecord, VolumeError> {
        let mut parent = self.get(reference).await?;
        // A read-only volume's backing is already published and shared: a
        // snapshot references those layers as they are. Publishing here tried
        // to replace an immutable backing and failed the whole snapshot with
        // "must enter uploading state before replacing its backing".
        if parent.mode == VolumeMode::ReadOnly {
            return Ok(parent);
        }
        // A running sandbox restacks its volume upper into this same local
        // image config before capture. Publish that latest state before making
        // the logical volume snapshot.
        let owner = parent.reserved_by_sandbox_id.clone();
        if let Some(owner) = owner.as_deref() {
            self.recover_and_publish_backings(owner, std::slice::from_ref(&parent.id))
                .await?;
            parent = self.get(reference).await?;
        } else {
            self.publish_backing(&mut parent).await?;
            self.persist_catalog(&parent).await?;
            self.cache_record(parent.clone()).await;
        }
        Ok(parent)
    }

    pub async fn reserve(&self, reference: &str, owner: &str) -> Result<(), VolumeError> {
        let mut record = self.get(reference).await?;
        match record.status {
            VolumeStatus::Uploading => return Err(VolumeError::Uploading(record.id.clone())),
            VolumeStatus::Failed => return Err(VolumeError::Failed(record.id.clone())),
            VolumeStatus::Ready => {}
        }
        if record.publish_state == VolumePublishState::Discarded {
            return Err(VolumeError::PendingPublish(record.id.clone()));
        }

        // During an outage, reservations are host-local. A pending record is
        // already local even when the primary has recovered but its publish
        // has not completed.
        if self.primary_unavailable() || record.publish_state != VolumePublishState::Published {
            if record.mode == VolumeMode::ReadOnly {
                if !record.read_only_mounts.iter().any(|entry| entry == owner) {
                    record.read_only_mounts.push(owner.to_owned());
                }
            } else if let Some(existing) = record.reserved_by_sandbox_id.as_deref() {
                if existing != owner {
                    return Err(VolumeError::Reserved(existing.to_owned()));
                }
            } else {
                record.reserved_by_sandbox_id = Some(owner.to_owned());
            }
            if record.publish_state == VolumePublishState::Published {
                self.write_lease(&record.id, owner).await?;
            }
            self.write_local_record(&record).await?;
            self.cache_record(record).await;
            return Ok(());
        }

        if record.mode == VolumeMode::ReadOnly {
            match self
                .repository
                .reserve_read_only_volume(&record.id, owner)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    let error = repository_error(error);
                    if matches!(error, VolumeError::StoreUnavailable(_)) {
                        if !record.read_only_mounts.iter().any(|entry| entry == owner) {
                            record.read_only_mounts.push(owner.to_owned());
                        }
                        self.write_local_record(&record).await?;
                        self.cache_record(record).await;
                        return Ok(());
                    }
                    return Err(error);
                }
            }
            if !record.read_only_mounts.iter().any(|entry| entry == owner) {
                record.read_only_mounts.push(owner.to_owned());
            }
            debug!(volume_id = %record.id, "read-only volume reserved");
            self.cache_record(record).await;
            return Ok(());
        }

        match self.repository.reserve_volume(&record.id, owner).await {
            Ok(Some(existing)) => return Err(VolumeError::Reserved(existing)),
            Ok(None) => {}
            Err(error) => {
                let error = repository_error(error);
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    if let Some(existing) = record.reserved_by_sandbox_id.as_deref() {
                        if existing != owner {
                            return Err(VolumeError::Reserved(existing.to_owned()));
                        }
                    } else {
                        record.reserved_by_sandbox_id = Some(owner.to_owned());
                    }
                    self.write_lease(&record.id, owner).await?;
                    self.write_local_record(&record).await?;
                    self.cache_record(record).await;
                    return Ok(());
                }
                return Err(error);
            }
        }
        record.reserved_by_sandbox_id = Some(owner.to_owned());
        debug!(volume_id = %record.id, "exclusive volume reserved");
        self.cache_record(record).await;
        Ok(())
    }

    pub async fn replace_owner_for(
        &self,
        owner: &str,
        new_owner: Option<&str>,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        for volume_id in volume_ids {
            let mut local = self.get(volume_id).await?;
            let local_state = local.publish_state != VolumePublishState::Published
                || self.pending_record_path(volume_id).exists()
                || self.primary_unavailable();
            if local_state {
                match new_owner {
                    None => {
                        if self.read_local_record(volume_id).await.is_some() {
                            self.release_local_owner(volume_id, owner).await?;
                        } else if local.replace_owner(owner, None) {
                            self.write_local_record(&local).await?;
                            self.cache_record(local).await;
                        }
                    }
                    Some(new_owner) => {
                        if local.replace_owner(owner, Some(new_owner)) {
                            if local.publish_state == VolumePublishState::Published {
                                self.write_lease(volume_id, new_owner).await?;
                            }
                            self.write_local_record(&local).await?;
                            self.cache_record(local).await;
                        }
                    }
                }
                continue;
            }

            match self
                .repository
                .replace_volume_owner_for(volume_id, owner, new_owner)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    let error = repository_error(error);
                    if matches!(error, VolumeError::StoreUnavailable(_)) {
                        match new_owner {
                            None => {
                                if self.read_local_record(volume_id).await.is_some() {
                                    self.release_local_owner(volume_id, owner).await?;
                                } else if local.replace_owner(owner, None) {
                                    self.write_local_record(&local).await?;
                                    self.cache_record(local).await;
                                }
                            }
                            Some(new_owner) => {
                                if local.replace_owner(owner, Some(new_owner)) {
                                    self.write_lease(volume_id, new_owner).await?;
                                    self.write_local_record(&local).await?;
                                    self.cache_record(local).await;
                                }
                            }
                        }
                        continue;
                    }
                    return Err(error);
                }
            }
            if new_owner.is_none() {
                self.remove_lease(volume_id).await;
                self.remove_local_record(volume_id).await;
            }
            if let Some(record) = self.records.write().await.get_mut(volume_id) {
                record.replace_owner(owner, new_owner);
            }
            match new_owner {
                Some(new_owner) => debug!(
                    volume_id = %volume_id,
                    previous_owner = %owner,
                    new_owner = %new_owner,
                    "volume reservation owner replaced"
                ),
                None => debug!(volume_id = %volume_id, %owner, "volume reservation released"),
            }
        }
        Ok(())
    }

    /// Keep an incomplete capture unavailable after its sandbox is stopped.
    pub(crate) async fn fail_backings(
        &self,
        owner: &str,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        for volume_id in volume_ids {
            let mut record = self.get(volume_id).await?;
            if record.reserved_by_sandbox_id.as_deref() == Some(owner) {
                record.status = VolumeStatus::Failed;
                self.persist_catalog(&record).await?;
                self.cache_record(record).await;
            }
        }
        Ok(())
    }

    pub async fn publish_backings(
        &self,
        owner: &str,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        let mut records = Vec::with_capacity(volume_ids.len());
        for volume_id in volume_ids {
            let record = self.get(volume_id).await?;
            if record.mounted_by(owner) {
                records.push(record);
            }
        }
        self.publish_records(owner, records).await
    }

    /// Restores deterministic node-local config paths after a server restart.
    pub async fn recover_backings(
        &self,
        owner: &str,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        for volume_id in volume_ids {
            let mut record = self.get(volume_id).await?;
            if record.reserved_by_sandbox_id.as_deref() != Some(owner) {
                continue;
            }
            if record.backing_image_config.is_none() {
                let path = self.data_dir(&record.id).join("image.json");
                if !path.exists() {
                    record.status = VolumeStatus::Failed;
                    if let Err(error) = self.persist_catalog(&record).await {
                        warn!(
                            volume_id = %record.id,
                            %error,
                            "failed to persist volume failure status"
                        );
                    }
                    self.cache_record(record.clone()).await;
                    warn!(
                        volume_id = %record.id,
                        path = %path.display(),
                        "reserved volume backing is missing"
                    );
                    return Err(VolumeError::Storage(format!(
                        "local backing for reserved volume '{}' is missing",
                        record.id
                    )));
                }
                record.backing_image_config = Some(path);
                debug!(volume_id = %record.id, %owner, "volume backing recovered");
                self.cache_record(record).await;
            }
        }
        Ok(())
    }

    pub async fn recover_and_publish_backings(
        &self,
        owner: &str,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        self.recover_backings(owner, volume_ids).await?;
        self.publish_backings(owner, volume_ids).await
    }

    async fn publish_records(
        &self,
        owner: &str,
        records: Vec<VolumeRecord>,
    ) -> Result<(), VolumeError> {
        for mut record in records {
            if record.reserved_by_sandbox_id.as_deref() != Some(owner) {
                continue;
            }

            // A host-local record must never attempt a primary write while
            // the breaker is open. Seal directly and leave the pending file
            // for the recovery publisher.
            if record.publish_state != VolumePublishState::Published || self.primary_unavailable() {
                self.seal_pending_record(&mut record, None, None).await?;
                continue;
            }

            // Publish the state transition before uploading any writable
            // upper layer so other nodes cannot mount stale content.
            record.status = VolumeStatus::Uploading;
            if let Err(error) = self.persist_catalog(&record).await {
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    self.seal_pending_record(&mut record, None, None).await?;
                    continue;
                }
                self.mark_publication_failed(record, "mark_uploading", &error)
                    .await;
                return Err(error);
            }
            self.cache_record(record.clone()).await;
            debug!(volume_id = %record.id, "publishing volume backing");
            if let Err(error) = self.publish_backing(&mut record).await {
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    self.seal_pending_record(&mut record, None, None).await?;
                    continue;
                }
                self.mark_publication_failed(record, "publish_backing", &error)
                    .await;
                return Err(error);
            }
            record.status = VolumeStatus::Ready;
            if let Err(error) = self.persist_catalog(&record).await {
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    self.seal_pending_record(&mut record, None, None).await?;
                    continue;
                }
                self.mark_publication_failed(record, "mark_ready", &error)
                    .await;
                return Err(error);
            }
            info!(
                volume_id = %record.id,
                layer_count = record.backing_layers.len(),
                "volume backing published"
            );
            self.cache_record(record).await;
        }
        Ok(())
    }

    async fn mark_publication_failed(
        &self,
        mut record: VolumeRecord,
        stage: &'static str,
        error: &VolumeError,
    ) {
        record.status = VolumeStatus::Failed;
        if let Err(status_error) = self.persist_catalog(&record).await {
            warn!(
                volume_id = %record.id,
                error = %status_error,
                "failed to persist volume failure status"
            );
        }
        warn!(
            volume_id = %record.id,
            stage,
            %error,
            "volume backing publication failed"
        );
        self.cache_record(record).await;
    }

    async fn cache_record(&self, record: VolumeRecord) {
        self.records.write().await.insert(record.id.clone(), record);
    }

    async fn publish_backing(&self, record: &mut VolumeRecord) -> Result<(), VolumeError> {
        if let Some(path) = record.backing_image_config.as_deref() {
            record.backing_layers =
                crate::snapshot::store::store_volume_layers(self.repository.as_ref(), path)
                    .await
                    .map_err(repository_error)?;
        }
        Ok(())
    }

    async fn persist_catalog(&self, record: &VolumeRecord) -> Result<(), VolumeError> {
        if record.publish_state != VolumePublishState::Published || self.primary_unavailable() {
            return self.write_local_record(record).await;
        }
        self.repository
            .put_volume(record.clone())
            .await
            .map_err(repository_error)
    }

    // ---- host-local catalog paths ----

    /// `<volumes root>/local/records` — durable records for volumes that only
    /// exist on this host (outage-created or awaiting deferred publish).
    fn local_records_dir(&self) -> PathBuf {
        self.local_root.join("records")
    }

    fn local_volume_record_path(&self, volume_id: &str) -> PathBuf {
        self.local_records_dir().join(format!("{volume_id}.json"))
    }

    /// Runnable `image.json` for a pending volume, pointing at staged layers.
    fn local_volume_image_config_path(&self, volume_id: &str) -> PathBuf {
        self.local_records_dir()
            .join(format!("{volume_id}.image.json"))
    }

    /// `<volumes root>/pending/<volume_id>.layers/` — staged commit files.
    fn local_volume_layer_dir(&self, volume_id: &str) -> PathBuf {
        self.pending_dir().join(format!("{volume_id}.layers"))
    }

    /// `<volumes root>/pending/<volume_id>.json` — contract pending record.
    fn pending_record_path(&self, volume_id: &str) -> PathBuf {
        self.pending_dir().join(format!("{volume_id}.json"))
    }

    /// Staged commit file for one managed-layer digest.
    pub(crate) fn pending_layer_path(&self, volume_id: &str, digest: &str) -> PathBuf {
        self.local_volume_layer_dir(volume_id)
            .join(pending_layer_file_name(digest))
    }

    /// `<volumes root>/local/leases/<volume_id>.json` — host-local reservation.
    fn local_lease_path(&self, volume_id: &str) -> PathBuf {
        self.local_root
            .join("leases")
            .join(format!("{volume_id}.json"))
    }

    async fn write_json_file(
        &self,
        path: &Path,
        value: &impl Serialize,
    ) -> Result<(), VolumeError> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
        }
        let temporary = path.with_extension(format!("tmp-{}", Uuid::now_v7().simple()));
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|error| VolumeError::Storage(error.to_string()))?;
        tokio::fs::write(&temporary, bytes)
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;
        tokio::fs::rename(&temporary, path)
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;
        Ok(())
    }

    async fn read_json_file<T: serde::de::DeserializeOwned>(&self, path: &Path) -> Option<T> {
        match tokio::fs::read(path).await {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(value) => Some(value),
                Err(error) => {
                    warn!(path = %path.display(), %error, "skipping unreadable volume file");
                    None
                }
            },
            Err(_) => None,
        }
    }

    async fn write_local_record(&self, record: &VolumeRecord) -> Result<(), VolumeError> {
        self.write_json_file(&self.local_volume_record_path(&record.id), record)
            .await
    }

    async fn read_local_record(&self, volume_id: &str) -> Option<VolumeRecord> {
        self.read_json_file(&self.local_volume_record_path(volume_id))
            .await
    }

    async fn remove_local_record(&self, volume_id: &str) {
        let _ = tokio::fs::remove_file(self.local_volume_record_path(volume_id)).await;
        let _ = tokio::fs::remove_file(self.local_volume_image_config_path(volume_id)).await;
    }

    async fn write_pending_record(
        &self,
        pending: &PendingPublishRecord,
    ) -> Result<(), VolumeError> {
        self.write_json_file(&self.pending_record_path(&pending.volume_id), pending)
            .await
    }

    async fn read_pending_record(&self, volume_id: &str) -> Option<PendingPublishRecord> {
        self.read_json_file(&self.pending_record_path(volume_id))
            .await
    }

    async fn write_lease(&self, volume_id: &str, owner: &str) -> Result<(), VolumeError> {
        self.write_json_file(
            &self.local_lease_path(volume_id),
            &LocalVolumeLease {
                owner: owner.to_owned(),
                host_id: self.host_id.clone(),
            },
        )
        .await
    }

    async fn read_lease(&self, volume_id: &str) -> Option<LocalVolumeLease> {
        self.read_json_file(&self.local_lease_path(volume_id)).await
    }

    async fn remove_lease(&self, volume_id: &str) {
        let _ = tokio::fs::remove_file(self.local_lease_path(volume_id)).await;
    }

    // ---- outage-mode seal and deferred publish ----

    /// Whether the repository reports the primary store unreachable and the
    /// read fallback is serving traffic.
    fn primary_unavailable(&self) -> bool {
        self.repository.primary_unavailable()
    }

    /// Seals the record's writable upper into host-local pending state without
    /// touching the store: stage every file-backed layer under
    /// `pending/<id>.layers/`, write a runnable `image.json` that points at
    /// them, write the local catalog record, then the contract pending file
    /// last — a crash before the pending file leaves the record out of the
    /// publisher's scan.
    async fn seal_pending_record(
        &self,
        record: &mut VolumeRecord,
        alias: Option<String>,
        expected_target: Option<String>,
    ) -> Result<(), VolumeError> {
        let layer_dir = self.local_volume_layer_dir(&record.id);
        // Ensure a runnable image config exists; records cloned from remote
        // backing layers may have none yet.
        if record
            .backing_image_config
            .as_ref()
            .is_none_or(|path| !path.exists())
        {
            let destination = self.data_dir(&record.id).join("image.json");
            let synthesized = crate::repository::materialize_volume_backing_with_local(
                self.repository.as_ref(),
                &record.backing_layers,
                &destination,
                Some(layer_dir.as_path()),
            )
            .await
            .map_err(repository_error)?;
            record.backing_image_config = Some(synthesized);
        }
        let layers = crate::snapshot::store::prepare_volume_backing_locally(
            self.repository.as_ref(),
            record
                .backing_image_config
                .as_deref()
                .expect("image config ensured"),
            &layer_dir,
        )
        .await
        .map_err(repository_error)?;
        record.backing_layers = layers.clone();
        // Rewrite the runnable config to point at the staged bytes so mounts
        // keep working if the source data dir is later removed.
        let local_config = self.local_volume_image_config_path(&record.id);
        crate::repository::materialize_volume_backing_with_local(
            self.repository.as_ref(),
            &layers,
            &local_config,
            Some(layer_dir.as_path()),
        )
        .await
        .map_err(repository_error)?;
        record.backing_image_config = Some(local_config);
        record.status = VolumeStatus::Ready;
        record.publish_state = VolumePublishState::Pending;
        self.write_local_record(record).await?;
        self.write_pending_record(&PendingPublishRecord {
            volume_id: record.id.clone(),
            parent_volume_id: record.parent_volume_id.clone(),
            alias,
            expected_target,
            layers: layers
                .iter()
                .filter_map(|layer| match layer {
                    OverlaybdLayerRef::Managed(layer) => Some(layer.digest.clone()),
                    OverlaybdLayerRef::External(_) => None,
                })
                .collect(),
            created_at_unix_ms: now_unix_ms(),
        })
        .await?;
        self.cache_record(record.clone()).await;
        Ok(())
    }

    /// Refreshes only the alias promotion intent of an existing pending record
    /// (a promote arriving after the seal). Keeps the pinned layer list.
    async fn update_pending_alias(
        &self,
        volume_id: &str,
        alias: String,
        expected_target: Option<String>,
    ) -> Result<(), VolumeError> {
        let mut pending = self.read_pending_record(volume_id).await.ok_or_else(|| {
            VolumeError::Storage(format!("missing pending record for volume '{volume_id}'"))
        })?;
        pending.alias = Some(alias);
        pending.expected_target = expected_target;
        self.write_pending_record(&pending).await
    }

    /// Marks a pending volume discarded and drops its staged bytes and pinned
    /// record, keeping the host-local catalog record so `GET` can still report
    /// `publishState: discarded`.
    async fn discard_pending_volume(&self, record: &mut VolumeRecord) -> Result<(), VolumeError> {
        let _ = tokio::fs::remove_file(self.pending_record_path(&record.id)).await;
        let layer_dir = self.local_volume_layer_dir(&record.id);
        if let Err(error) = tokio::fs::remove_dir_all(&layer_dir).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(volume_id = %record.id, %error, "failed to drop pending layer dir");
            }
        }
        record.publish_state = VolumePublishState::Discarded;
        self.write_local_record(record).await?;
        self.cache_record(record.clone()).await;
        Ok(())
    }

    /// Best-effort deferred publish sweep. Runs when the primary recovered
    /// (breaker cleared) and from the server's pending publisher; opportunistic
    /// calls short-circuit while the outage signal is up or nothing is pending.
    pub async fn publish_pending_publications(&self) {
        if self.primary_unavailable() {
            return;
        }
        let _publish_guard = self.pending_publish_lock.lock().await;
        let pending_dir = self.pending_dir();
        let mut entries = match tokio::fs::read_dir(&pending_dir).await {
            Ok(entries) => entries,
            Err(_) => return,
        };
        let mut volume_ids = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension() == Some(std::ffi::OsStr::new("json")) {
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    volume_ids.push(stem.to_owned());
                }
            }
        }
        for volume_id in volume_ids {
            if self.primary_unavailable() {
                break; // Store went down again mid-sweep.
            }
            if let Err(error) = self.publish_pending_volume(&volume_id).await {
                warn!(volume_id = %volume_id, %error, "pending volume publish failed");
            }
        }
    }

    /// Publishes one pending volume: upload staged layers the store lacks,
    /// write the durable record, CAS the alias, discard on conflict, then
    /// remove the pending file last. Idempotent across restarts because the
    /// pending file is the last thing removed.
    async fn publish_pending_volume(&self, volume_id: &str) -> Result<(), VolumeError> {
        let Some(pending) = self.read_pending_record(volume_id).await else {
            return Ok(());
        };
        let Some(mut record) = self.read_local_record(volume_id).await else {
            // Orphaned pending file without a catalog record — drop it so the
            // sweep does not spin on it forever.
            let _ = tokio::fs::remove_file(self.pending_record_path(volume_id)).await;
            return Ok(());
        };
        if record.publish_state == VolumePublishState::Discarded {
            let _ = tokio::fs::remove_file(self.pending_record_path(volume_id)).await;
            return Ok(());
        }

        for layer in &pending.layers {
            let key = BlobKey::Layer {
                digest: layer.clone(),
                role: LayerRole::Rootfs,
            };
            if self
                .repository
                .has_blob_on_primary(&key)
                .await
                .map_err(repository_error)?
            {
                continue;
            }
            let staged = self.pending_layer_path(volume_id, layer);
            if !staged.exists() {
                return Err(VolumeError::Storage(format!(
                    "pending layer '{}' staged bytes missing for volume '{volume_id}'",
                    layer
                )));
            }
            self.repository
                .upload_managed_layer(layer, &staged)
                .await
                .map_err(repository_error)?;
        }

        record.publish_state = VolumePublishState::Published;
        record.status = VolumeStatus::Ready;
        // Reconcile the reservation the host kept locally into the durable
        // record at publish time.
        if let Some(lease) = self.read_lease(volume_id).await {
            record.reserved_by_sandbox_id = Some(lease.owner);
        }
        let exists = self
            .repository
            .get_volume(volume_id)
            .await
            .map_err(repository_error)?
            .is_some();
        if exists {
            let mut uploading = record.clone();
            uploading.status = VolumeStatus::Uploading;
            self.repository
                .put_volume(uploading)
                .await
                .map_err(repository_error)?;
            self.repository
                .put_volume(record.clone())
                .await
                .map_err(repository_error)?;
        } else if let Err(error) = self
            .repository
            .create_volume(record.clone())
            .await
            .map_err(repository_error)
        {
            if matches!(error, VolumeError::NameConflict(_)) {
                warn!(
                    volume_id = %record.id,
                    "pending volume name taken during outage; discarding"
                );
                self.discard_pending_volume(&mut record).await?;
                return Ok(());
            }
            return Err(error);
        }

        if record.mode == VolumeMode::ReadOnly {
            for owner in &record.read_only_mounts {
                self.repository
                    .reserve_read_only_volume(&record.id, owner)
                    .await
                    .map_err(repository_error)?;
            }
        } else if let Some(owner) = record.reserved_by_sandbox_id.as_deref() {
            if let Some(existing) = self
                .repository
                .reserve_volume(&record.id, owner)
                .await
                .map_err(repository_error)?
            {
                return Err(VolumeError::Reserved(existing));
            }
        }

        if let Some(alias) = pending.alias.as_deref() {
            match catalog::promote_alias(
                self.repository.as_ref(),
                alias,
                &record.id,
                pending.expected_target.as_deref(),
            )
            .await
            .map_err(repository_error)?
            {
                VolumeAliasMove::Promoted => {}
                VolumeAliasMove::Conflict { current_target } => {
                    warn!(
                        volume_id = %record.id,
                        alias = %alias,
                        current_target = %current_target,
                        "pending promotion lost to a newer head; deleting and discarding"
                    );
                    if let Err(error) = self.repository.delete_volume(&record.id).await {
                        warn!(
                            volume_id = %record.id,
                            %error,
                            "failed to delete losing pending volume record"
                        );
                    }
                    self.discard_pending_volume(&mut record).await?;
                    return Ok(());
                }
            }
        }

        // Contract order: pending file last, then node-local leftovers.
        let _ = tokio::fs::remove_file(self.pending_record_path(volume_id)).await;
        self.remove_lease(volume_id).await;
        self.remove_local_record(volume_id).await;
        let layer_dir = self.local_volume_layer_dir(volume_id);
        if let Err(error) = tokio::fs::remove_dir_all(&layer_dir).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(volume_id = %volume_id, %error, "failed to drop published pending layers");
            }
        }
        self.records.write().await.remove(volume_id);
        info!(volume_id = %volume_id, "pending volume published");
        Ok(())
    }

    /// Drops the writable upper of an exclusive volume without uploading —
    /// the `volumes=discard` sandbox-delete policy.
    ///
    /// A read-only volume's backing is a shared, immutable base: other
    /// sandboxes may be mounting it right now, so the delete policy only
    /// releases this owner's share and leaves the node-local backing (and the
    /// next create's materialized config) in place.
    pub async fn discard_volumes(
        &self,
        owner: &str,
        volume_ids: &[String],
    ) -> Result<(), VolumeError> {
        for volume_id in volume_ids {
            let mut record = self.get(volume_id).await?;
            if !record.mounted_by(owner) {
                continue;
            }
            if record.publish_state != VolumePublishState::Published {
                // Outage-sealed chain: nothing reached the store; drop staged
                // bytes and mark the local record discarded.
                self.discard_pending_volume(&mut record).await?;
                self.release_local_owner(volume_id, owner).await?;
                continue;
            }
            let discard_backing = record.mode == VolumeMode::Exclusive
                && record.reserved_by_sandbox_id.as_deref() == Some(owner)
                && record.read_only_mounts.is_empty();
            if discard_backing {
                let data_dir = self.data_dir(volume_id);
                if let Err(error) = tokio::fs::remove_dir_all(&data_dir).await {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        return Err(VolumeError::Storage(error.to_string()));
                    }
                }
                self.records.write().await.remove(volume_id);
            }
            // The published record's layers stay: they describe the chain the
            // volume was cloned from and may pin shared ancestors. The store
            // reservation is released here (the commit path does it through
            // replace_owner_for); on outage it lingers until reconcile.
            self.release_local_owner(volume_id, owner).await?;
            match self
                .repository
                .replace_volume_owner_for(volume_id, owner, None)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    let error = repository_error(error);
                    if !matches!(error, VolumeError::StoreUnavailable(_)) {
                        return Err(error);
                    }
                }
            }
            if discard_backing {
                info!(volume_id = %volume_id, "volume backing discarded without upload");
            } else {
                info!(volume_id = %volume_id, "volume mount released without discarding shared backing");
            }
        }
        Ok(())
    }

    /// Releases a host-local lease or pending-record reservation without
    /// touching the store; store reconciliation happens on publish.
    async fn release_local_owner(&self, volume_id: &str, owner: &str) -> Result<(), VolumeError> {
        self.remove_lease(volume_id).await;
        if let Some(mut local) = self.read_local_record(volume_id).await {
            local.replace_owner(owner, None);
            if local.publish_state == VolumePublishState::Published
                && local.reserved_by_sandbox_id.is_none()
                && local.read_only_mounts.is_empty()
                && self.read_pending_record(volume_id).await.is_none()
            {
                self.remove_local_record(volume_id).await;
            } else {
                self.write_local_record(&local).await?;
            }
        }
        if let Some(record) = self.records.write().await.get_mut(volume_id) {
            record.replace_owner(owner, None);
        }
        Ok(())
    }

    /// CAS-moves `alias` onto `volume`. Returns `Pending` when the primary is
    /// unavailable — the intent is persisted in the pending record and the
    /// deferred publisher replays the CAS on recovery.
    pub async fn promote(
        &self,
        reference: &str,
        alias: &str,
        expected_target: Option<&str>,
    ) -> Result<PromoteOutcome, VolumeError> {
        validate_alias(alias)?;
        if let Some(expected) = expected_target {
            validate_volume_id(expected)?;
        }
        let mut record = self.get(reference).await?;
        match record.status {
            // Promoting a chain that is still uploading could publish an
            // incomplete chain; refuse rather than wait.
            VolumeStatus::Uploading => return Err(VolumeError::Uploading(record.id.clone())),
            VolumeStatus::Failed => return Err(VolumeError::Failed(record.id.clone())),
            VolumeStatus::Ready => {}
        }

        if self.primary_unavailable() || record.publish_state != VolumePublishState::Published {
            if record.publish_state == VolumePublishState::Discarded {
                return Err(VolumeError::PendingPublish(format!(
                    "volume '{}' publication was discarded",
                    record.id
                )));
            }
            // Ensure a pending record exists carrying the sealed chain, then
            // attach the promotion intent to it.
            if self.read_pending_record(&record.id).await.is_none() {
                self.seal_pending_record(&mut record, None, None).await?;
            }
            self.update_pending_alias(
                &record.id,
                alias.to_owned(),
                expected_target.map(str::to_owned),
            )
            .await?;
            return Ok(PromoteOutcome::Pending {
                alias: alias.to_owned(),
            });
        }

        match catalog::promote_alias(self.repository.as_ref(), alias, &record.id, expected_target)
            .await
        {
            Ok(VolumeAliasMove::Promoted) => Ok(PromoteOutcome::Promoted {
                alias: alias.to_owned(),
                volume_id: record.id,
            }),
            Ok(VolumeAliasMove::Conflict { current_target }) => Ok(PromoteOutcome::Conflict {
                alias: alias.to_owned(),
                current_target,
            }),
            Err(error) => {
                let error = repository_error(error);
                if matches!(error, VolumeError::StoreUnavailable(_)) {
                    if self.read_pending_record(&record.id).await.is_none() {
                        self.seal_pending_record(&mut record, None, None).await?;
                    }
                    self.update_pending_alias(
                        &record.id,
                        alias.to_owned(),
                        expected_target.map(str::to_owned),
                    )
                    .await?;
                    return Ok(PromoteOutcome::Pending {
                        alias: alias.to_owned(),
                    });
                }
                Err(error)
            }
        }
    }

    /// Head-alias target among this host's pending chains descending from
    /// `alias` — preferred over the mirror's head during outage resolution.
    async fn local_pending_head(&self, alias: &str) -> Option<String> {
        let pending_dir = self.pending_dir();
        let mut entries = tokio::fs::read_dir(&pending_dir).await.ok()?;
        let mut newest: Option<(u64, String)> = None;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension() != Some(std::ffi::OsStr::new("json")) {
                continue;
            }
            let Some(pending) = self.read_json_file::<PendingPublishRecord>(&path).await else {
                continue;
            };
            if pending.alias.as_deref() != Some(alias) {
                continue;
            }
            // Candidate only if the sealed chain is still complete locally or
            // in the mirror. Incomplete newest chains are skipped so an older
            // complete pending head can still be selected.
            if let Some(record) = self.read_local_record(&pending.volume_id).await {
                if record.publish_state == VolumePublishState::Pending
                    && self.volume_chain_complete(&record).await.unwrap_or(false)
                {
                    let newer = newest
                        .as_ref()
                        .is_none_or(|(stamp, _)| pending.created_at_unix_ms >= *stamp);
                    if newer {
                        newest = Some((pending.created_at_unix_ms, pending.volume_id.clone()));
                    }
                }
            }
        }
        newest.map(|(_, volume_id)| volume_id)
    }

    /// Removes a volume's node-local artifacts entirely (local record, staged
    /// layers, pending file, lease). Used when a pending volume is deleted for
    /// real rather than discarded.
    async fn remove_local_volume(&self, volume_id: &str) -> Result<(), VolumeError> {
        self.records.write().await.remove(volume_id);
        self.remove_lease(volume_id).await;
        self.remove_local_record(volume_id).await;
        let _ = tokio::fs::remove_file(self.pending_record_path(volume_id)).await;
        let layer_dir = self.local_volume_layer_dir(volume_id);
        if let Err(error) = tokio::fs::remove_dir_all(&layer_dir).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(volume_id = %volume_id, %error, "failed to drop local layer dir");
            }
        }
        Ok(())
    }

    async fn create_empty_backing(
        &self,
        volume_id: &str,
        size_mb: u64,
    ) -> Result<PathBuf, VolumeError> {
        let directory = self.data_dir(volume_id);
        let raw = directory.join("base.ext4");
        let commit = directory.join("base.commit");
        let image_config = directory.join("image.json");
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;

        let result = async {
            let file = tokio::fs::File::create(&raw)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            file.set_len(
                size_mb
                    .checked_mul(BYTES_PER_MB)
                    .ok_or(VolumeError::InvalidSize)?,
            )
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;
            drop(file);
            let status = Command::new("mkfs.ext4")
                .args(["-q", "-F"])
                .arg(&raw)
                .status()
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            if !status.success() {
                return Err(VolumeError::Storage(format!(
                    "mkfs.ext4 exited with status {status}"
                )));
            }
            overlaybd::tools::package_raw_as_overlaybd(&raw, &commit)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            let config = ImageConfig {
                lowers: vec![LayerConfig {
                    file: commit.to_string_lossy().into_owned(),
                    ..LayerConfig::default()
                }],
                ..ImageConfig::default()
            };
            let bytes = serde_json::to_vec_pretty(&config)
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            tokio::fs::write(&image_config, bytes)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            let _ = tokio::fs::remove_file(&raw).await;
            Ok(image_config)
        }
        .await;

        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&directory).await;
        }
        result
    }

    async fn create_child_backing(
        &self,
        volume_id: &str,
        parent_config: &Path,
    ) -> Result<PathBuf, VolumeError> {
        let directory = self.data_dir(volume_id);
        let image_config = directory.join("image.json");
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| VolumeError::Storage(error.to_string()))?;

        let result = async {
            let bytes = tokio::fs::read(parent_config)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            let mut config: ImageConfig = serde_json::from_slice(&bytes)
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            for (index, layer) in config.lowers.iter_mut().enumerate() {
                if layer.file.is_empty() {
                    continue;
                }
                let source = Path::new(&layer.file);
                let extension = source
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("layer");
                let destination = directory.join(format!("lower-{index}.{extension}"));
                if let Err(link_error) = tokio::fs::hard_link(source, &destination).await {
                    tokio::fs::copy(source, &destination).await.map_err(|copy_error| {
                        VolumeError::Storage(format!(
                            "clone volume layer '{}' (hard link failed: {link_error}; copy failed: {copy_error})",
                            source.display()
                        ))
                    })?;
                }
                layer.file = destination.to_string_lossy().into_owned();
            }
            let bytes = serde_json::to_vec_pretty(&config)
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            tokio::fs::write(&image_config, bytes)
                .await
                .map_err(|error| VolumeError::Storage(error.to_string()))?;
            Ok(image_config.clone())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&directory).await;
        }
        result
    }
}

/// Volume ids and layer file names pinned against a node-local data sweep.
#[derive(Default)]
struct PinnedLocalVolumes {
    volume_ids: HashSet<String>,
    /// File names ([`pending_layer_file_name`]) of staged layer bytes.
    layer_files: HashSet<String>,
}

/// One node-local volume data directory eligible for eviction.
struct LocalDataCandidate {
    volume_id: String,
    path: PathBuf,
    size: u64,
    /// Directory mtime; `None` when unavailable, treated as oldest.
    modified: Option<SystemTime>,
}

/// Recursively sums the regular-file bytes below `directory` and reports
/// whether any file is named by `pinned_files`. Hard-linked layers are counted
/// once per directory, so this can over-estimate what a removal actually
/// frees; erring high only evicts earlier.
async fn local_data_size(directory: &Path, pinned_files: &HashSet<String>) -> (u64, bool) {
    let mut total = 0u64;
    let mut holds_pinned = false;
    let mut stack = vec![directory.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&directory).await {
            Ok(entries) => entries,
            Err(error) => {
                debug!(
                    path = %directory.display(),
                    %error,
                    "failed to size node-local volume data"
                );
                continue;
            }
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    debug!(
                        path = %directory.display(),
                        %error,
                        "failed to size node-local volume data"
                    );
                    break;
                }
            };
            if !holds_pinned
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| pinned_files.contains(name))
            {
                holds_pinned = true;
            }
            match entry.file_type().await {
                Ok(file_type) if file_type.is_dir() => stack.push(entry.path()),
                Ok(file_type) if file_type.is_file() => {
                    if let Ok(metadata) = entry.metadata().await {
                        total = total.saturating_add(metadata.len());
                    }
                }
                _ => {}
            }
        }
    }
    (total, holds_pinned)
}

/// Pins the volume id named by a pending record's file name when the record
/// itself cannot be parsed.
fn pin_local_data_by_stem(pinned: &mut HashSet<String>, path: &Path) {
    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
        if is_valid_volume_component(stem) {
            pinned.insert(stem.to_owned());
        }
    }
}

fn repository_error(error: RepositoryError) -> VolumeError {
    match error {
        RepositoryError::VolumeNotFound { lookup } => VolumeError::NotFound(lookup),
        RepositoryError::VolumeNameConflict { name } => VolumeError::NameConflict(name),
        RepositoryError::StoreUnavailable { reason } => VolumeError::StoreUnavailable(reason),
        error => VolumeError::Storage(error.to_string()),
    }
}

fn encode_volume_cursor(volume_id: String) -> String {
    URL_SAFE_NO_PAD.encode(volume_id)
}

fn decode_volume_cursor(token: &str) -> Result<String, VolumeError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| VolumeError::InvalidNextToken)?;
    let volume_id = String::from_utf8(bytes).map_err(|_| VolumeError::InvalidNextToken)?;
    validate_volume_id(&volume_id).map_err(|_| VolumeError::InvalidNextToken)?;
    Ok(volume_id)
}

fn validate_name(name: &str) -> Result<(), VolumeError> {
    if is_valid_volume_component(name) {
        Ok(())
    } else {
        Err(VolumeError::InvalidName)
    }
}

fn validate_volume_id(id: &str) -> Result<(), VolumeError> {
    if is_valid_volume_component(id) {
        Ok(())
    } else {
        Err(VolumeError::Storage(format!("invalid volume id '{id}'")))
    }
}

/// Result of `VolumeManager::promote`, mirroring the three response states.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromoteOutcome {
    /// The alias CAS moved to the volume.
    Promoted { alias: String, volume_id: String },
    /// The alias already targets something else.
    Conflict {
        alias: String,
        current_target: String,
    },
    /// Primary store unavailable; the publish intent is recorded locally and
    /// the deferred publisher replays the CAS on recovery.
    Pending { alias: String },
}

/// Aliases use the same component alphabet as names and ids but carry their
/// own error variant so API callers get a 400 that names the field.
fn validate_alias(alias: &str) -> Result<(), VolumeError> {
    if is_valid_volume_component(alias) {
        Ok(())
    } else {
        Err(VolumeError::InvalidAlias(alias.to_owned()))
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Best-effort stable node identity for local lease records.
fn local_host_id() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|hostname| hostname.trim().to_string())
                .filter(|hostname| !hostname.is_empty())
        })
        .unwrap_or_else(|| "localhost".to_string())
}

/// Virtual block-device size, in bytes, that an OverlayBD image advertises,
/// read from the topmost layer of its stack that is materialized on this node.
///
/// `None` when no layer is local — an OverlayBD-native image whose blobs still
/// live in the registry, for instance. Volume creation never downloads layer
/// data, so the mount (which opens the image) verifies the size in that case.
async fn source_virtual_size_bytes(config_path: &Path) -> Option<u64> {
    let bytes = match tokio::fs::read(config_path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(config = %config_path.display(), %error, "cannot read overlaybd image config");
            return None;
        }
    };
    let config: ImageConfig = match serde_json::from_slice(&bytes) {
        Ok(config) => config,
        Err(error) => {
            warn!(config = %config_path.display(), %error, "cannot parse overlaybd image config");
            return None;
        }
    };
    // Lowers are ordered bottom-to-top; the top layer carries the device size.
    for layer in config.lowers.iter().rev() {
        let Some(path) = resolve_local_layer_path(layer) else {
            continue;
        };
        match read_overlaybd_layer_virtual_size(&path) {
            Ok(size) => return Some(size),
            Err(error) => {
                warn!(layer = %path.display(), %error, "cannot read overlaybd layer metadata");
                break;
            }
        }
    }
    None
}

/// Recorded size for a volume created from an image of `virtual_size_bytes`:
/// the requested size (which must match) or the image's own size. A size the
/// MiB record cannot represent is refused rather than rounded, because any
/// rounded record would disagree with the device at mount.
fn resolve_image_size_mb(
    requested_mb: Option<u64>,
    virtual_size_bytes: u64,
) -> Result<u64, VolumeError> {
    match requested_mb {
        Some(requested_mb) => {
            if requested_mb.checked_mul(BYTES_PER_MB) == Some(virtual_size_bytes) {
                Ok(requested_mb)
            } else {
                Err(VolumeError::SizeMismatch {
                    requested_mb,
                    source_bytes: virtual_size_bytes,
                })
            }
        }
        None if virtual_size_bytes.is_multiple_of(BYTES_PER_MB) => {
            Ok(virtual_size_bytes / BYTES_PER_MB)
        }
        None => Err(VolumeError::SourceSizeNotMiBAligned { virtual_size_bytes }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use overlaybd::backend::local::LocalFile;
    use overlaybd::config::{ImageConfig, LayerConfig};
    use overlaybd::index_file::{CommitArgs, LSMTFile};
    use overlaybd::virtual_file::VirtualFile;

    use super::{
        pending_layer_file_name, PendingPublishRecord, VolumeCompactionState, VolumeError,
        VolumeEviction, VolumeLimits, VolumeManager, VolumeMode, VolumePublishState, VolumeRecord,
        VolumeStatus, BYTES_PER_MB,
    };
    use crate::digest::sha256_digest;
    use crate::repository::{DocumentKey, RepositoryError};
    use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};
    use crate::snapshot::{ManagedLayer, OverlaybdLayerRef};
    use crate::volume::{catalog, VolumeAliasMove, VolumeCatalog};

    async fn manager_at(root: &Path) -> VolumeManager {
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: root.join("repository"),
            cache_root: Some(root.join("cache")),
            runtime_cache_root: Some(root.join("runtime")),
        })
        .expect("POSIX snapshot backend");
        VolumeManager::open_with_repository(root.join("volumes/catalog"), backend.repository())
            .await
            .expect("volume manager")
    }

    /// Opens a manager whose eviction budget is `max_local_data_bytes`, with a
    /// sweep interval long enough that only explicit sweeps run during a test.
    async fn manager_with_budget(root: &Path, max_local_data_bytes: u64) -> VolumeManager {
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: root.join("repository"),
            cache_root: Some(root.join("cache")),
            runtime_cache_root: Some(root.join("runtime")),
        })
        .expect("POSIX snapshot backend");
        VolumeManager::open_with_repository_and_limits(
            root.join("volumes/catalog"),
            backend.repository(),
            VolumeLimits {
                eviction: VolumeEviction {
                    max_local_data_bytes,
                    interval: Duration::from_secs(3600),
                },
                ..VolumeLimits::default()
            },
        )
        .await
        .expect("volume manager")
    }

    /// Creates `bytes` of node-local volume data under the manager root.
    fn write_local_data(root: &Path, volume_id: &str, bytes: usize) -> PathBuf {
        let directory = root.join("volumes/data").join(volume_id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("base.commit"), vec![0u8; bytes]).unwrap();
        directory
    }

    fn set_directory_modified(directory: &Path, modified: SystemTime) {
        std::fs::File::open(directory)
            .expect("open volume data directory")
            .set_modified(modified)
            .expect("set volume data directory mtime");
    }

    /// One sealed raw overlaybd layer holding the given page writes.
    async fn sealed_layer(dir: &Path, name: &str, vsize: u64, writes: &[(u64, u8)]) -> PathBuf {
        let data = Arc::new(
            LocalFile::new(dir.join(format!("{name}.data"))).expect("create layer data file"),
        );
        let index = Arc::new(
            LocalFile::new(dir.join(format!("{name}.index"))).expect("create layer index file"),
        );
        let layer = LSMTFile::create(data, Some(index), vsize, false)
            .await
            .expect("create layer");
        for (offset, byte) in writes {
            layer
                .write_at(*offset, &[*byte; 4096])
                .await
                .expect("write layer page");
        }
        let commit_path = dir.join(format!("{name}.commit"));
        let output: Arc<dyn VirtualFile> =
            Arc::new(LocalFile::new(&commit_path).expect("create layer commit output"));
        layer
            .commit_with_args(CommitArgs::new(output))
            .await
            .expect("commit raw layer");
        commit_path
    }

    /// Creates a published two-layer volume and moves `alias` onto it.
    async fn two_layer_chain(root: &Path, manager: &VolumeManager) -> VolumeRecord {
        // The volume below records 1024 MiB, so its layers must advertise the
        // same device size.
        let vsize = 1024 * BYTES_PER_MB;
        let base = sealed_layer(root, "chain-base", vsize, &[(0, 0x11)]).await;
        let top = sealed_layer(root, "chain-top", vsize, &[(4096, 0x22)]).await;
        let config = ImageConfig {
            lowers: vec![
                LayerConfig {
                    file: base.to_string_lossy().into_owned(),
                    ..LayerConfig::default()
                },
                LayerConfig {
                    file: top.to_string_lossy().into_owned(),
                    ..LayerConfig::default()
                },
            ],
            ..ImageConfig::default()
        };
        let path = root.join("chain-source.json");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let record = manager
            .create(
                "chain".to_owned(),
                VolumeMode::Exclusive,
                None,
                Some(path),
                1024,
            )
            .await
            .expect("publish chain volume");
        assert_eq!(record.backing_layers.len(), 2);
        manager
            .promote(&record.id, "cache-head", None)
            .await
            .expect("promote chain alias");
        record
    }

    /// One sealed layer of `vsize` bytes plus an image config naming it: the
    /// shape of a resolved image-backed volume source.
    async fn single_layer_image(root: &Path, name: &str, vsize: u64) -> PathBuf {
        let layer = sealed_layer(root, name, vsize, &[(0, 0x33)]).await;
        let config = ImageConfig {
            lowers: vec![LayerConfig {
                file: layer.to_string_lossy().into_owned(),
                ..LayerConfig::default()
            }],
            ..ImageConfig::default()
        };
        let path = root.join(format!("{name}.json"));
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        path
    }

    #[tokio::test]
    async fn image_backed_volume_must_match_the_image_virtual_size() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let source = single_layer_image(temp.path(), "image-source", 4096 * BYTES_PER_MB).await;

        // The record must not claim a smaller device than the backing image:
        // the mount opens the device at the recorded size and would fail.
        assert_eq!(
            manager
                .create(
                    "wrong-size".to_owned(),
                    VolumeMode::Exclusive,
                    None,
                    Some(source.clone()),
                    2048,
                )
                .await
                .unwrap_err(),
            VolumeError::SizeMismatch {
                requested_mb: 2048,
                source_bytes: 4096 * BYTES_PER_MB,
            }
        );

        let volume = manager
            .create(
                "right-size".to_owned(),
                VolumeMode::Exclusive,
                None,
                Some(source.clone()),
                4096,
            )
            .await
            .expect("matching size");
        assert_eq!(volume.size_mb, 4096);

        // An omitted size adopts the image's own virtual size.
        let adopted = manager
            .create_with_options(
                "adopted-size".to_owned(),
                VolumeMode::Exclusive,
                None,
                Some(source),
                None,
                false,
            )
            .await
            .expect("omitted size adopts the image size");
        assert_eq!(adopted.size_mb, 4096);
    }

    #[tokio::test]
    async fn image_backed_volume_refuses_a_size_the_record_cannot_represent() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        // 1 MiB + 1 byte is not a whole number of MiB.
        let source = single_layer_image(temp.path(), "unaligned-source", BYTES_PER_MB + 1).await;

        assert_eq!(
            manager
                .create_with_options(
                    "unaligned-adopted".to_owned(),
                    VolumeMode::Exclusive,
                    None,
                    Some(source.clone()),
                    None,
                    false,
                )
                .await
                .unwrap_err(),
            VolumeError::SourceSizeNotMiBAligned {
                virtual_size_bytes: BYTES_PER_MB + 1,
            }
        );
        // No MiB size matches the image either, so a given size reports the
        // mismatch it is.
        assert_eq!(
            manager
                .create_with_options(
                    "unaligned-given".to_owned(),
                    VolumeMode::Exclusive,
                    None,
                    Some(source),
                    Some(1),
                    false,
                )
                .await
                .unwrap_err(),
            VolumeError::SizeMismatch {
                requested_mb: 1,
                source_bytes: BYTES_PER_MB + 1,
            }
        );
    }

    async fn published_volume(root: &Path, manager: &VolumeManager) -> VolumeRecord {
        let layer = root.join("base.commit");
        std::fs::write(&layer, b"published volume layer").unwrap();
        let config = ImageConfig {
            lowers: vec![
                LayerConfig {
                    file: layer.to_string_lossy().into_owned(),
                    ..LayerConfig::default()
                },
                LayerConfig {
                    repo_blob_url: "https://registry.example.test/v2/cache/blobs".to_owned(),
                    digest: sha256_digest(b"external volume layer"),
                    size: 21,
                    ..LayerConfig::default()
                },
            ],
            ..ImageConfig::default()
        };
        let path = root.join("source.json");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        manager
            .create(
                "parent".to_owned(),
                VolumeMode::Exclusive,
                None,
                Some(path),
                1024,
            )
            .await
            .expect("publish initial volume")
    }

    fn append_local_layer(record: &VolumeRecord) {
        let path = record.backing_image_config.as_ref().unwrap();
        let layer = path.parent().unwrap().join("unpublished.commit");
        std::fs::write(&layer, b"new volume writes").unwrap();
        let mut config = overlaybd::config::load_image_config(path).unwrap();
        config.lowers.push(LayerConfig {
            file: layer.to_string_lossy().into_owned(),
            ..LayerConfig::default()
        });
        std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn published_volume_clones_survive_parent_deletion_without_local_files() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let parent = published_volume(temp.path(), &manager).await;
        // A stale local config must not override the committed backing, even
        // when the manager still has the config path in its in-memory cache.
        std::fs::write(
            parent.backing_image_config.as_ref().unwrap(),
            b"stale config",
        )
        .unwrap();
        let cold_manager = manager_at(temp.path()).await;
        let mut children = Vec::new();
        for (index, (manager, mode)) in [
            (&manager, VolumeMode::ReadOnly),
            (&cold_manager, VolumeMode::Exclusive),
        ]
        .into_iter()
        .enumerate()
        {
            let child = manager
                .create(
                    format!("child-{index}"),
                    mode,
                    Some(parent.id.clone()),
                    None,
                    1024,
                )
                .await
                .expect("clone committed volume without reading local files");
            assert_eq!(child.backing_layers, parent.backing_layers);
            assert_eq!(child.mode, mode);
            assert!(child.backing_image_config.is_none());
            assert!(!manager.data_dir(&child.id).exists());
            children.push(child);
        }
        manager.delete(&parent.id).await.unwrap();
        let restarted = manager_at(temp.path()).await;
        for child in children {
            let child = restarted.materialize_backing(&child.id).await.unwrap();
            let config =
                overlaybd::config::load_image_config(child.backing_image_config.unwrap()).unwrap();
            assert_eq!(
                std::fs::read(&config.lowers[0].file).unwrap(),
                b"published volume layer"
            );
            assert_eq!(
                config.lowers[0].digest,
                sha256_digest(b"published volume layer")
            );
            assert_eq!(config.lowers[0].size, 22);
            assert!(config.lowers[1].file.is_empty());
            assert_eq!(
                config.lowers[1].repo_blob_url,
                "https://registry.example.test/v2/cache/blobs"
            );
            assert_eq!(
                config.lowers[1].digest,
                sha256_digest(b"external volume layer")
            );
        }
    }

    #[tokio::test]
    async fn volume_generations_preserve_inherited_descriptors_and_new_writes() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let parent = published_volume(temp.path(), &manager).await;
        let seed = manager
            .create(
                "seed".to_owned(),
                VolumeMode::ReadOnly,
                Some(parent.id.clone()),
                None,
                1024,
            )
            .await
            .unwrap();
        manager.reserve(&seed.id, "builder").await.unwrap();
        let child = manager
            .create_child_for_owner(
                &seed.id,
                "work".to_owned(),
                VolumeMode::Exclusive,
                1024,
                "builder",
                "builder",
            )
            .await
            .unwrap();
        assert_eq!(child.backing_layers, parent.backing_layers);
        let child = manager.materialize_backing(&child.id).await.unwrap();
        let config =
            overlaybd::config::load_image_config(child.backing_image_config.as_ref().unwrap())
                .unwrap();
        assert_eq!(
            config.lowers[0].digest,
            sha256_digest(b"published volume layer")
        );
        assert_eq!(config.lowers[0].size, 22);
        append_local_layer(&child);
        manager
            .recover_and_publish_backings("builder", std::slice::from_ref(&child.id))
            .await
            .unwrap();
        manager
            .replace_owner_for("builder", None, &[seed.id, child.id.clone()])
            .await
            .unwrap();
        let published = manager.get(&child.id).await.unwrap();
        assert_eq!(
            &published.backing_layers[..2],
            parent.backing_layers.as_slice()
        );
        assert_eq!(
            published.backing_layers[2],
            OverlaybdLayerRef::Managed(ManagedLayer {
                digest: sha256_digest(b"new volume writes"),
                size: 17,
                uuid: None,
            })
        );
        let next_seed = manager
            .create(
                "next-seed".to_owned(),
                VolumeMode::ReadOnly,
                Some(child.id),
                None,
                1024,
            )
            .await
            .unwrap();
        assert_eq!(next_seed.backing_layers, published.backing_layers);
        assert!(next_seed.backing_image_config.is_none());
    }

    #[tokio::test]
    async fn reserved_volume_clone_retains_unpublished_local_layers() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let parent = published_volume(temp.path(), &manager).await;
        manager.reserve(&parent.id, "source").await.unwrap();
        append_local_layer(&parent);
        let child = manager
            .create_child_for_owner(
                &parent.id,
                "fork".to_owned(),
                VolumeMode::Exclusive,
                1024,
                "source",
                "child",
            )
            .await
            .unwrap();
        assert!(child.backing_layers.is_empty());
        manager
            .replace_owner_for("source", None, std::slice::from_ref(&parent.id))
            .await
            .unwrap();
        manager.delete(&parent.id).await.unwrap();
        manager
            .recover_and_publish_backings("child", std::slice::from_ref(&child.id))
            .await
            .unwrap();
        let child = manager.get(&child.id).await.unwrap();
        assert_eq!(child.backing_layers.len(), 3);
        assert_eq!(
            child.backing_layers[2],
            OverlaybdLayerRef::Managed(ManagedLayer {
                digest: sha256_digest(b"new volume writes"),
                size: 17,
                uuid: None,
            })
        );
    }

    #[tokio::test]
    async fn published_volume_clone_validates_source_state_and_size() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let mut parent = published_volume(temp.path(), &manager).await;
        assert_eq!(
            manager
                .create(
                    "wrong-size".to_owned(),
                    VolumeMode::ReadOnly,
                    Some(parent.id.clone()),
                    None,
                    2048
                )
                .await
                .unwrap_err(),
            VolumeError::SizeMismatch {
                requested_mb: 2048,
                source_bytes: 1024 * BYTES_PER_MB,
            }
        );
        manager.reserve(&parent.id, "owner").await.unwrap();
        assert_eq!(
            manager
                .create(
                    "reserved".to_owned(),
                    VolumeMode::ReadOnly,
                    Some(parent.id.clone()),
                    None,
                    1024
                )
                .await
                .unwrap_err(),
            VolumeError::Reserved("owner".to_owned())
        );
        for status in [VolumeStatus::Uploading, VolumeStatus::Failed] {
            parent.status = status;
            manager.persist_catalog(&parent).await.unwrap();
            let error = manager
                .create(
                    "unready".to_owned(),
                    VolumeMode::ReadOnly,
                    Some(parent.id.clone()),
                    None,
                    1024,
                )
                .await
                .unwrap_err();
            assert_eq!(
                error,
                match status {
                    VolumeStatus::Uploading => VolumeError::Uploading(parent.id.clone()),
                    VolumeStatus::Failed => VolumeError::Failed(parent.id.clone()),
                    VolumeStatus::Ready => unreachable!(),
                }
            );
        }
    }

    #[test]
    fn pending_publish_record_uses_contract_shape() {
        let record = PendingPublishRecord {
            volume_id: "vol_child".to_owned(),
            parent_volume_id: Some("vol_parent".to_owned()),
            alias: Some("cache-head".to_owned()),
            expected_target: None,
            layers: vec!["sha256:abc".to_owned()],
            created_at_unix_ms: 42,
        };
        let value = serde_json::to_value(record).expect("serialize pending record");
        assert_eq!(
            value,
            serde_json::json!({
                "volumeId": "vol_child",
                "parentVolumeId": "vol_parent",
                "alias": "cache-head",
                "expectedTarget": null,
                "layers": ["sha256:abc"],
                "createdAtUnixMs": 42
            })
        );
    }

    #[test]
    fn pending_publish_state_defaults_to_published() {
        let record: VolumeRecord = serde_json::from_value(serde_json::json!({
            "id": "vol_old",
            "name": "old",
            "mode": "Exclusive",
            "sizeMb": 1024,
            "status": "ready",
            "reservedBySandboxId": null,
            "backingLayers": [],
            "readOnlyMounts": []
        }))
        .expect("deserialize legacy volume record");
        assert_eq!(record.publish_state, VolumePublishState::Published);
        assert_eq!(record.parent_volume_id, None);
    }

    #[test]
    fn unavailable_repository_errors_map_to_the_outage_signal() {
        assert_eq!(
            super::repository_error(RepositoryError::StoreUnavailable {
                reason: "connection refused".to_owned()
            }),
            VolumeError::StoreUnavailable("connection refused".to_owned())
        );
        assert_eq!(
            super::repository_error(RepositoryError::VolumeNotFound {
                lookup: "vol_gone".to_owned()
            }),
            VolumeError::NotFound("vol_gone".to_owned())
        );
    }

    #[tokio::test]
    async fn local_pending_head_prefers_newest_complete_pending_chain() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        for (volume_id, created_at_unix_ms) in [("vol_old", 1), ("vol_new", 2)] {
            let record = VolumeRecord {
                id: volume_id.to_owned(),
                name: volume_id.to_owned(),
                mode: VolumeMode::Exclusive,
                size_mb: 1024,
                status: VolumeStatus::Ready,
                reserved_by_sandbox_id: None,
                backing_image_config: None,
                backing_layers: Vec::new(),
                read_only_mounts: Vec::new(),
                gc_when_unaliased: false,
                deleting: false,
                parent_volume_id: None,
                publish_state: VolumePublishState::Pending,
            };
            manager.write_local_record(&record).await.unwrap();
            manager
                .write_pending_record(&PendingPublishRecord {
                    volume_id: record.id.clone(),
                    parent_volume_id: None,
                    alias: Some("cache-head".to_owned()),
                    expected_target: None,
                    layers: Vec::new(),
                    created_at_unix_ms,
                })
                .await
                .unwrap();
            manager.cache_record(record).await;
        }
        assert_eq!(
            manager.local_pending_head("cache-head").await,
            Some("vol_new".to_owned())
        );
    }

    #[tokio::test]
    async fn pending_publisher_is_idempotent_after_record_publication() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let layer_bytes = b"pending layer bytes";
        let digest = sha256_digest(layer_bytes);
        let record = VolumeRecord {
            id: "vol_pending".to_owned(),
            name: "pending".to_owned(),
            mode: VolumeMode::Exclusive,
            size_mb: 1024,
            status: VolumeStatus::Ready,
            reserved_by_sandbox_id: None,
            backing_image_config: None,
            backing_layers: vec![OverlaybdLayerRef::Managed(ManagedLayer {
                digest: digest.clone(),
                size: layer_bytes.len() as u64,
                uuid: None,
            })],
            read_only_mounts: Vec::new(),
            gc_when_unaliased: false,
            deleting: false,
            parent_volume_id: None,
            publish_state: VolumePublishState::Pending,
        };
        manager.write_local_record(&record).await.unwrap();
        let staged = manager.pending_layer_path(&record.id, &digest);
        tokio::fs::create_dir_all(staged.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&staged, layer_bytes).await.unwrap();
        manager
            .write_pending_record(&PendingPublishRecord {
                volume_id: record.id.clone(),
                parent_volume_id: None,
                alias: None,
                expected_target: None,
                layers: vec![digest],
                created_at_unix_ms: 1,
            })
            .await
            .unwrap();
        manager.publish_pending_publications().await;
        assert!(!manager.pending_record_path(&record.id).exists());
        assert_eq!(
            manager.get(&record.id).await.unwrap().publish_state,
            VolumePublishState::Published
        );
        manager.publish_pending_publications().await;
        assert_eq!(
            manager.get(&record.id).await.unwrap().publish_state,
            VolumePublishState::Published
        );
    }

    #[tokio::test]
    async fn pending_record_files_are_distinct_from_volume_records() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        assert_ne!(
            manager.pending_record_path("vol_pending"),
            manager.local_volume_record_path("vol_pending")
        );
        assert_eq!(
            manager.pending_record_path("vol_pending"),
            manager.pending_dir().join("vol_pending.json")
        );
    }

    #[tokio::test]
    async fn posix_volume_alias_promotion_is_compare_and_swap() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let volume = published_volume(temp.path(), &manager).await;
        let repository = manager.repository.clone();
        assert_eq!(
            catalog::promote_alias(repository.as_ref(), "cache-head", &volume.id, None)
                .await
                .expect("promote alias"),
            VolumeAliasMove::Promoted
        );
        assert_eq!(
            catalog::promote_alias(
                repository.as_ref(),
                "cache-head",
                "vol_other",
                Some("vol_wrong")
            )
            .await
            .expect("read conflict"),
            VolumeAliasMove::Conflict {
                current_target: volume.id.clone()
            }
        );
        // Promotion is idempotent for the current target.
        assert_eq!(
            catalog::promote_alias(repository.as_ref(), "cache-head", &volume.id, None)
                .await
                .expect("idempotent promote"),
            VolumeAliasMove::Promoted
        );
        let recorded = repository
            .get_document(DocumentKey::VolumeAlias("cache-head".to_owned()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<String>(&recorded).unwrap(),
            volume.id
        );
    }

    #[tokio::test]
    async fn discard_drops_local_upper_without_replacing_published_layers() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let volume = published_volume(temp.path(), &manager).await;
        let before = volume.backing_layers.clone();
        manager
            .reserve(&volume.id, "sandbox")
            .await
            .expect("reserve");
        append_local_layer(&volume);
        let data_dir = manager.data_dir(&volume.id);
        assert!(data_dir.exists());
        manager
            .discard_volumes("sandbox", std::slice::from_ref(&volume.id))
            .await
            .expect("discard");
        assert!(!data_dir.exists());
        let stored = manager.get(&volume.id).await.expect("stored volume");
        // The published record's chain is untouched: discard drops only the
        // writable upper this host held.
        assert_eq!(stored.backing_layers, before);
    }

    #[tokio::test]
    async fn discard_of_a_read_only_volume_keeps_the_shared_backing() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let source = published_volume(temp.path(), &manager).await;
        let source_config = source.backing_image_config.expect("source backing");
        let shared = manager
            .create(
                "shared-read-only".to_owned(),
                VolumeMode::ReadOnly,
                None,
                Some(source_config),
                1024,
            )
            .await
            .expect("create read-only volume");
        let backing = manager.data_dir(&shared.id).join("image.json");
        assert!(backing.exists(), "read-only volume has a backing config");

        manager
            .reserve(&shared.id, "sandbox-a")
            .await
            .expect("reserve a");
        manager
            .reserve(&shared.id, "sandbox-b")
            .await
            .expect("reserve b");

        // The delete policy must not yank a shared read-only base out from
        // under another sandbox (or the next create) that mounts it.
        manager
            .discard_volumes("sandbox-a", std::slice::from_ref(&shared.id))
            .await
            .expect("discard sandbox-a");
        assert!(
            backing.exists(),
            "shared read-only backing survives discard"
        );
        let stored = manager.get(&shared.id).await.expect("volume record");
        assert!(!stored
            .read_only_mounts
            .iter()
            .any(|owner| owner == "sandbox-a"));
        assert!(stored
            .read_only_mounts
            .iter()
            .any(|owner| owner == "sandbox-b"));

        manager
            .discard_volumes("sandbox-b", std::slice::from_ref(&shared.id))
            .await
            .expect("discard sandbox-b");
        assert!(
            backing.exists(),
            "a read-only backing is never discarded by the delete policy"
        );
    }

    #[tokio::test]
    async fn materialize_backing_rebuilds_a_missing_published_config() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let volume = published_volume(temp.path(), &manager).await;
        let config = volume.backing_image_config.clone().expect("backing config");
        // Simulate a sweep that removed the backing while the record stayed
        // cached: the next use must rebuild it instead of handing out the
        // vanished path.
        std::fs::remove_file(&config).expect("remove backing config");
        let rebuilt = manager
            .materialize_backing(&volume.id)
            .await
            .expect("rematerialize backing");
        let path = rebuilt.backing_image_config.expect("rebuilt config");
        assert!(path.exists());
        assert_eq!(path.parent(), Some(manager.data_dir(&volume.id).as_path()));
    }

    #[tokio::test]
    async fn empty_volume_keeps_its_live_node_local_backing() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;
        let empty = manager
            .create(
                "empty-volume".to_owned(),
                VolumeMode::Exclusive,
                None,
                None,
                64,
            )
            .await
            .expect("create empty volume");
        let backing = manager.data_dir(&empty.id).join("image.json");
        assert!(backing.exists());
        // The node-local backing *is* an empty volume's data; materializing it
        // again must keep the live path rather than clearing the record.
        let live = manager.materialize_backing(&empty.id).await.expect("live");
        assert_eq!(
            live.backing_image_config.as_deref(),
            Some(backing.as_path())
        );
        assert!(backing.exists());
    }

    #[tokio::test]
    async fn create_from_snapshot_preserves_read_only_mode() {
        let temp = tempfile::tempdir().expect("temporary volume repository");
        let manager = manager_at(temp.path()).await;

        let restored = manager
            .create_from_snapshot(
                "restored-read-only".to_owned(),
                VolumeMode::ReadOnly,
                1024,
                vec![OverlaybdLayerRef::Managed(ManagedLayer {
                    digest: "sha256:abc".to_owned(),
                    size: 4096,
                    uuid: None,
                })],
            )
            .await
            .expect("restore volume snapshot");

        assert_eq!(restored.mode, VolumeMode::ReadOnly);
        assert_eq!(
            manager
                .get(&restored.id)
                .await
                .expect("persisted volume")
                .mode,
            VolumeMode::ReadOnly
        );
    }

    #[tokio::test]
    async fn compact_swaps_alias_to_a_single_layer_successor() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let record = two_layer_chain(temp.path(), &manager).await;

        let compacted = manager.compact("cache-head").await.expect("compact");
        assert_eq!(compacted.state, VolumeCompactionState::Swapped);
        assert_eq!(compacted.depth_before, 2);
        assert!(compacted.bytes_before > 0);
        assert!(compacted.bytes_after > 0);
        let successor_id = compacted.target.clone().expect("successor id");

        let successor = manager.get(&successor_id).await.expect("successor record");
        assert_eq!(successor.backing_layers.len(), 1);
        assert_eq!(
            successor.parent_volume_id.as_deref(),
            Some(record.id.as_str())
        );
        assert_eq!(
            manager.get("cache-head").await.expect("alias target").id,
            successor.id
        );
        // The previous chain is untouched and remains usable.
        let previous = manager.get(&record.id).await.expect("old record");
        assert_eq!(previous.backing_layers, record.backing_layers);

        let noop = manager.compact("cache-head").await.expect("second compact");
        assert_eq!(noop.state, VolumeCompactionState::Noop);
        assert_eq!(noop.depth_before, 1);
        assert_eq!(noop.bytes_after, 0);
        assert_eq!(noop.target.as_deref(), Some(successor.id.as_str()));
    }

    #[tokio::test]
    async fn compact_rejects_unknown_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;

        assert!(matches!(
            manager.compact("missing-head").await,
            Err(VolumeError::NotFound(alias)) if alias == "missing-head"
        ));
        assert!(matches!(
            manager.compact("../escape").await,
            Err(VolumeError::InvalidAlias(_))
        ));
    }

    #[tokio::test]
    async fn eviction_pins_pending_volume_and_its_parent() {
        let temp = tempfile::tempdir().unwrap();
        // The three data directories total 192 bytes; a 100 byte budget can
        // only be met by evicting the single unpinned one.
        let manager = manager_with_budget(temp.path(), 100).await;
        for volume_id in ["vol_a", "vol_b", "vol_c"] {
            write_local_data(temp.path(), volume_id, 64);
        }
        let pending = temp.path().join("volumes/pending");
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(
            pending.join("vol_c.json"),
            serde_json::to_vec(&serde_json::json!({
                "volumeId": "vol_c",
                "parentVolumeId": "vol_b",
                "alias": "cache-0000000000000000",
                "expectedTarget": serde_json::Value::Null,
                "layers": ["sha256:abc"],
                "createdAtUnixMs": 1,
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(manager.evict_local_data().await.unwrap(), 64);
        assert!(!manager.data_dir("vol_a").exists());
        assert!(manager.data_dir("vol_b").exists());
        assert!(manager.data_dir("vol_c").exists());
    }

    #[tokio::test]
    async fn eviction_never_evicts_a_pending_layers_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 1).await;
        let pinned = write_local_data(temp.path(), "vol_pinned", 64);
        // A directory holding a file named by a pending record's layer digest
        // must survive even when the volume id itself is not pinned.
        std::fs::write(
            pinned.join(pending_layer_file_name("sha256:abc")),
            vec![0u8; 32],
        )
        .unwrap();
        let candidate = write_local_data(temp.path(), "vol_other", 64);
        let pending = temp.path().join("volumes/pending");
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(
            pending.join("vol_pending.json"),
            serde_json::to_vec(&serde_json::json!({
                "volumeId": "vol_pending",
                "parentVolumeId": serde_json::Value::Null,
                "alias": serde_json::Value::Null,
                "expectedTarget": serde_json::Value::Null,
                "layers": ["sha256:abc"],
                "createdAtUnixMs": 1,
            }))
            .unwrap(),
        )
        .unwrap();

        let freed = manager.evict_local_data().await.unwrap();
        assert!(pinned.exists());
        assert!(!candidate.exists());
        assert!(freed > 0);
    }

    #[tokio::test]
    async fn eviction_pins_pending_volume_by_file_stem_when_record_is_unreadable() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 100).await;
        let pinned = write_local_data(temp.path(), "vol_pinned", 64);
        let candidate = write_local_data(temp.path(), "vol_other", 64);
        let pending = temp.path().join("volumes/pending");
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(pending.join("vol_pinned.json"), b"not json").unwrap();

        assert_eq!(manager.evict_local_data().await.unwrap(), 64);
        assert!(pinned.exists());
        assert!(!candidate.exists());
    }

    #[tokio::test]
    async fn eviction_never_removes_reserved_volume_data() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 1).await;
        let volume = published_volume(temp.path(), &manager).await;
        manager.reserve(&volume.id, "sandbox-1").await.unwrap();

        assert!(manager.data_dir(&volume.id).exists());
        assert_eq!(manager.evict_local_data().await.unwrap(), 0);
        assert!(manager.data_dir(&volume.id).exists());
    }

    #[tokio::test]
    async fn sweep_pre_delete_recheck_keeps_a_volume_reserved_after_the_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 1).await;
        let volume = published_volume(temp.path(), &manager).await;
        let data_dir = manager.data_dir(&volume.id);
        assert!(data_dir.exists());
        // The sweep's candidate snapshot predates the reservation; the
        // reservation must still win at delete time.
        let candidate = super::LocalDataCandidate {
            volume_id: volume.id.clone(),
            size: 64,
            path: data_dir.clone(),
            modified: None,
        };
        manager
            .reserve(&volume.id, "sandbox-race")
            .await
            .expect("reserve");
        assert_eq!(manager.evict_local_data_candidate(&candidate).await, 0);
        assert!(data_dir.exists(), "a reserved volume keeps its data");

        manager
            .replace_owner_for("sandbox-race", None, std::slice::from_ref(&volume.id))
            .await
            .expect("release reservation");
        assert!(manager.evict_local_data_candidate(&candidate).await > 0);
        assert!(!data_dir.exists(), "an unleased volume is evictable");
    }

    #[tokio::test]
    async fn eviction_never_removes_unpublished_local_volume_data() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 1).await;
        let directory = write_local_data(temp.path(), "vol_local", 64);
        manager
            .cache_record(VolumeRecord {
                id: "vol_local".to_owned(),
                name: "local".to_owned(),
                mode: VolumeMode::Exclusive,
                size_mb: 1024,
                status: VolumeStatus::Ready,
                reserved_by_sandbox_id: None,
                backing_image_config: Some(directory.join("image.json")),
                backing_layers: Vec::new(),
                read_only_mounts: Vec::new(),
                gc_when_unaliased: false,
                deleting: false,
                parent_volume_id: None,
                publish_state: VolumePublishState::Published,
            })
            .await;

        assert_eq!(manager.evict_local_data().await.unwrap(), 0);
        assert!(directory.exists());
    }

    #[tokio::test]
    async fn eviction_prefers_least_recently_modified_volume_data() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 64).await;
        let old = write_local_data(temp.path(), "vol_old", 64);
        let new = write_local_data(temp.path(), "vol_new", 64);
        set_directory_modified(
            &old,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        );
        set_directory_modified(&new, SystemTime::now());

        assert_eq!(manager.evict_local_data().await.unwrap(), 64);
        assert!(!old.exists());
        assert!(new.exists());
    }

    #[tokio::test]
    async fn eviction_with_zero_budget_is_a_noop() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 0).await;
        let directory = write_local_data(temp.path(), "vol_kept", 64);

        assert_eq!(manager.evict_local_data().await.unwrap(), 0);
        assert!(directory.exists());
    }

    #[tokio::test]
    async fn evicted_published_volume_data_is_refetched_on_next_use() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_with_budget(temp.path(), 1).await;
        let volume = published_volume(temp.path(), &manager).await;
        assert!(manager.data_dir(&volume.id).exists());

        assert!(manager.evict_local_data().await.unwrap() > 0);
        assert!(!manager.data_dir(&volume.id).exists());
        assert!(!manager.records.read().await.contains_key(&volume.id));

        let record = manager.materialize_backing(&volume.id).await.unwrap();
        let config_path = record
            .backing_image_config
            .expect("re-fetched backing config");
        assert!(config_path.exists());
        assert!(config_path.starts_with(manager.data_dir(&volume.id)));
        assert_eq!(record.backing_layers, volume.backing_layers);
    }

    #[tokio::test]
    async fn pending_publications_pin_their_volumes_and_layers_for_gc() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let pending = temp.path().join("volumes/pending");
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(
            pending.join("vol_child.json"),
            serde_json::to_vec(&PendingPublishRecord {
                volume_id: "vol_child".to_owned(),
                parent_volume_id: Some("vol_parent".to_owned()),
                alias: Some("cache-head".to_owned()),
                expected_target: Some("vol_parent".to_owned()),
                layers: vec!["sha256:abc".to_owned()],
                created_at_unix_ms: 1,
            })
            .unwrap(),
        )
        .unwrap();

        let pins = manager.gc_pins().await;
        assert_eq!(pins.volume_ids, vec!["vol_child", "vol_parent"]);
        assert_eq!(pins.layer_digests, vec!["sha256:abc"]);
    }

    #[tokio::test]
    async fn discard_releases_the_store_reservation() {
        let temp = tempfile::tempdir().unwrap();
        let manager = manager_at(temp.path()).await;
        let volume = published_volume(temp.path(), &manager).await;
        manager.reserve(&volume.id, "sandbox-1").await.unwrap();
        assert_eq!(
            manager
                .repository()
                .as_ref()
                .get_volume(&volume.id)
                .await
                .unwrap()
                .unwrap()
                .reserved_by_sandbox_id
                .as_deref(),
            Some("sandbox-1")
        );

        manager
            .discard_volumes("sandbox-1", std::slice::from_ref(&volume.id))
            .await
            .expect("discard volume backing");

        let stored = manager
            .repository()
            .as_ref()
            .get_volume(&volume.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.reserved_by_sandbox_id, None);
        assert!(!manager.data_dir(&volume.id).exists());
    }
}
