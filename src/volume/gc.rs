//! Repository-level garbage collection over managed layers and gc-able
//! volume records.
//!
//! Mark and sweep share one driver over every backend: the repository supplies
//! document reads, conditional document writes, layer enumeration, and layer
//! deletion. Concurrent runners coordinate through a CAS lease document, and
//! unreferenced objects are remembered in a tracking document so the grace
//! period survives restarts and multiple hosts.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use super::{VolumeCatalog, VolumePublishState, VolumeRecord, VolumeStatus};
use crate::repository::{
    DocumentChange, DocumentCollection, DocumentKey, Repository, RepositoryError, RepositoryResult,
};
use crate::snapshot::{
    CommittedAttachedDrive, CommittedSnapshot, SnapshotCatalog, SnapshotListFilter, SnapshotRecord,
};
use crate::types::OverlaybdLayerRef;

/// Counts reported by one repository-level garbage-collection pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageGcReport {
    /// Managed-layer objects still referenced by live records or aliases.
    pub marked_layers: u64,
    /// Managed-layer objects found unreferenced during this pass.
    pub unreferenced_layers: u64,
    /// Managed-layer objects deleted this pass; with `dry_run`, the count that
    /// would have been deleted.
    pub deleted_layers: u64,
    /// Volume records deleted this pass; with `dry_run`, the count that would
    /// have been deleted.
    pub deleted_volumes: u64,
    /// Bytes of managed-layer objects freed this pass.
    pub bytes_freed: u64,
    /// Whether this run held the store-wide garbage-collection lease. `false`
    /// means another runner's lease is live and nothing was marked or deleted.
    pub lease_held: bool,
}

/// Objects callers know are in use even though the store does not reference
/// them yet: host-local pending publications and their staged layer digests.
#[derive(Clone, Debug, Default)]
pub struct GcPins {
    /// Volume IDs never to collect (for example a pending publication).
    pub volume_ids: Vec<String>,
    /// Layer digests kept alive by an in-flight operation.
    pub layer_digests: Vec<String>,
}

impl GcPins {
    pub fn merge(&mut self, other: GcPins) {
        self.volume_ids.extend(other.volume_ids);
        self.layer_digests.extend(other.layer_digests);
    }
}

/// Persisted GC lease: one holder may sweep the store at a time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GcLease {
    /// Unique id of the process holding the lease.
    holder_id: String,
    /// Unix epoch milliseconds after which the lease is abandoned.
    expires_at_unix_ms: i64,
}

/// Store-persisted record of when each unreferenced object was first seen.
///
/// Keys are managed-layer digests and volume IDs; values are unix epoch
/// milliseconds. An entry is removed as soon as the object is referenced
/// again, and an object is only deleted once it has remained unreferenced
/// continuously for the requested grace period.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GcTrackingState {
    #[serde(default)]
    unreferenced_layers: HashMap<String, i64>,
    #[serde(default)]
    unreferenced_volumes: HashMap<String, i64>,
}

/// Pin document written by an operation that creates store objects before it
/// references them (volume compaction). Non-expired pins keep their layers
/// alive; expired pins are ignored so a crashed operation leaks nothing for
/// longer than the pin lifetime.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GcPinRecord {
    #[serde(default)]
    pub volume_id: Option<String>,
    #[serde(default)]
    pub layers: Vec<String>,
    #[serde(default)]
    pub expires_at_unix_ms: i64,
}

/// How long one GC run may hold the lease before another runner may take
/// over. Long enough to cover a full sweep, short enough that a crashed
/// runner does not block GC for long.
const GC_LEASE_TTL_MS: i64 = 10 * 60 * 1000;
/// CAS retry bound for tracking-state updates.
const GC_CAS_ATTEMPTS: usize = 5;
/// How long a compaction pin protects its objects.
const GC_PIN_TTL_MS: i64 = 60 * 60 * 1000;

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn managed_layer_digest(layer: &OverlaybdLayerRef) -> Option<&str> {
    match layer {
        OverlaybdLayerRef::Managed(managed) => Some(managed.digest.as_str()),
        OverlaybdLayerRef::External(_) => None,
    }
}

fn record_layers<'a>(record: &'a VolumeRecord) -> impl Iterator<Item = &'a str> + 'a {
    record
        .backing_layers
        .iter()
        .filter_map(managed_layer_digest)
}

fn collect_snapshot_layers(committed: &CommittedSnapshot, digests: &mut HashSet<String>) {
    for layer in &committed.rootfs_layers {
        if let Some(digest) = managed_layer_digest(layer) {
            digests.insert(digest.to_owned());
        }
    }
    for drive in &committed.attached_drives {
        let CommittedAttachedDrive::Overlaybd { layers, .. } = drive;
        for layer in layers {
            if let Some(digest) = managed_layer_digest(layer) {
                digests.insert(digest.to_owned());
            }
        }
    }
    for volume in &committed.volume_snapshots {
        for layer in &volume.layers {
            if let Some(digest) = managed_layer_digest(layer) {
                digests.insert(digest.to_owned());
            }
        }
    }
    for layer in &committed.memory_layers {
        digests.insert(layer.digest.clone());
    }
}

/// Whether the volume record may be collected at all. Reserved, mounted,
/// uploading, deleting, and not opted-in records are roots instead.
fn gc_candidate(record: &VolumeRecord) -> bool {
    record.gc_when_unaliased
        && record.status != VolumeStatus::Uploading
        && record.reserved_by_sandbox_id.is_none()
        && record.read_only_mounts.is_empty()
        && !record.deleting
        && record.publish_state == VolumePublishState::Published
}

fn pinned(record: &VolumeRecord) -> bool {
    record.reserved_by_sandbox_id.is_some()
        || !record.read_only_mounts.is_empty()
        || record.status == VolumeStatus::Uploading
        || record.publish_state != VolumePublishState::Published
        || record.deleting
        || !record.gc_when_unaliased
}

async fn list_all_volumes<R>(repository: &R) -> RepositoryResult<Vec<VolumeRecord>>
where
    R: Repository + ?Sized,
{
    let mut records = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = repository.list_volumes_page(cursor.as_deref(), 512).await?;
        records.extend(page.records);
        match page.next_volume_id {
            Some(next) => cursor = Some(next),
            None => return Ok(records),
        }
    }
}

/// Every non-expired pin in the store, as `(volume id, layer digests)`.
async fn stored_pins<R>(repository: &R, now: i64) -> RepositoryResult<Vec<GcPinRecord>>
where
    R: Repository + ?Sized,
{
    let mut pins = Vec::new();
    for (id, bytes) in repository
        .read_documents(DocumentCollection::GcPins)
        .await?
    {
        match serde_json::from_slice::<GcPinRecord>(&bytes) {
            Ok(pin) if pin.expires_at_unix_ms > now => pins.push(pin),
            Ok(_) => {
                // Expired: the operation that wrote it is gone. Removing the
                // document keeps the collection bounded.
                let _ = repository.delete_document(DocumentKey::GcPin(id)).await;
            }
            Err(error) => {
                warn!(
                    pin = %id,
                    %error,
                    "ignoring unreadable GC pin"
                );
            }
        }
    }
    Ok(pins)
}

/// Writes one pin document protecting `layers` (and optionally `volume_id`)
/// for [`GC_PIN_TTL_MS`].
pub(crate) async fn pin_objects<R>(
    repository: &R,
    id: &str,
    volume_id: Option<&str>,
    layers: &[String],
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let pin = GcPinRecord {
        volume_id: volume_id.map(str::to_owned),
        layers: layers.to_vec(),
        expires_at_unix_ms: now_unix_ms() + GC_PIN_TTL_MS,
    };
    let bytes = serde_json::to_vec(&pin)
        .map_err(|error| RepositoryError::backend("serialize GC pin", error))?;
    repository
        .put_document(DocumentKey::GcPin(id.to_owned()), bytes)
        .await
}

/// Removes a pin. Missing pins are success.
pub(crate) async fn unpin_objects<R>(repository: &R, id: &str) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    repository
        .delete_document(DocumentKey::GcPin(id.to_owned()))
        .await
}

async fn acquire_lease<R>(repository: &R, holder: &str, now: i64) -> RepositoryResult<bool>
where
    R: Repository + ?Sized,
{
    let lease = GcLease {
        holder_id: holder.to_owned(),
        expires_at_unix_ms: now.saturating_add(GC_LEASE_TTL_MS),
    };
    let bytes = serde_json::to_vec(&lease)
        .map_err(|error| RepositoryError::backend("serialize GC lease", error))?;
    let decided = Arc::new(Mutex::new(false));
    let outcome = Arc::clone(&decided);
    let owner = holder.to_owned();
    repository
        .update_document(
            DocumentKey::GcLease,
            Box::new(move |current| {
                let current = current
                    .map(|bytes| {
                        serde_json::from_slice::<GcLease>(bytes)
                            .map_err(|error| RepositoryError::backend("parse GC lease", error))
                    })
                    .transpose()?;
                let acquired = match &current {
                    None => true,
                    Some(lease) => lease.expires_at_unix_ms <= now || lease.holder_id == owner,
                };
                *outcome.lock().unwrap() = acquired;
                Ok(if acquired {
                    DocumentChange::Put(bytes.clone())
                } else {
                    DocumentChange::Keep
                })
            }),
        )
        .await?;
    let held = *decided.lock().unwrap();
    Ok(held)
}

async fn release_lease<R>(repository: &R, holder: &str) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let owner = holder.to_owned();
    repository
        .update_document(
            DocumentKey::GcLease,
            Box::new(move |current| {
                let Some(bytes) = current else {
                    return Ok(DocumentChange::Keep);
                };
                let lease: GcLease = match serde_json::from_slice(bytes) {
                    Ok(lease) => lease,
                    Err(_) => return Ok(DocumentChange::Delete),
                };
                Ok(if lease.holder_id == owner {
                    DocumentChange::Delete
                } else {
                    DocumentChange::Keep
                })
            }),
        )
        .await?;
    Ok(())
}

async fn read_tracking<R>(repository: &R) -> RepositoryResult<(GcTrackingState, Option<Vec<u8>>)>
where
    R: Repository + ?Sized,
{
    let bytes = repository.get_document(DocumentKey::GcTracking).await?;
    let state = match bytes.as_deref() {
        Some(bytes) => serde_json::from_slice(bytes).unwrap_or_default(),
        None => GcTrackingState::default(),
    };
    Ok((state, bytes))
}

/// Persists first-seen timestamps with a compare-and-swap, retrying while
/// another writer wins. Returns the state that was persisted.
async fn write_tracking<R>(
    repository: &R,
    observed_layers: &HashMap<String, i64>,
    observed_volumes: &HashMap<String, i64>,
) -> RepositoryResult<GcTrackingState>
where
    R: Repository + ?Sized,
{
    for _attempt in 0..GC_CAS_ATTEMPTS {
        let (current, current_bytes) = read_tracking(repository).await?;
        let mut state = current;
        state
            .unreferenced_layers
            .retain(|digest, _| observed_layers.contains_key(digest));
        for (digest, first_seen) in observed_layers {
            state
                .unreferenced_layers
                .entry(digest.clone())
                .or_insert(*first_seen);
        }
        state
            .unreferenced_volumes
            .retain(|volume_id, _| observed_volumes.contains_key(volume_id));
        for (volume_id, first_seen) in observed_volumes {
            state
                .unreferenced_volumes
                .entry(volume_id.clone())
                .or_insert(*first_seen);
        }
        let bytes = serde_json::to_vec(&state)
            .map_err(|error| RepositoryError::backend("serialize GC tracking", error))?;
        let expected = current_bytes.clone();
        let applied_to = repository
            .update_document(
                DocumentKey::GcTracking,
                Box::new(move |now| {
                    Ok(if now == expected.as_deref() {
                        DocumentChange::Put(bytes.clone())
                    } else {
                        DocumentChange::Keep
                    })
                }),
            )
            .await?;
        if applied_to == current_bytes {
            return Ok(state);
        }
    }
    Err(RepositoryError::Backend {
        message: "GC tracking state changed too often".to_owned(),
        source: None,
    })
}

/// Runs one mark-and-sweep pass.
///
/// `now` is the current unix epoch in milliseconds; it is a parameter so the
/// driver is deterministic in tests.
pub async fn run<R>(
    repository: &R,
    pins: &GcPins,
    grace_secs: u64,
    dry_run: bool,
    now: i64,
) -> RepositoryResult<StorageGcReport>
where
    R: Repository + ?Sized,
{
    let holder = format!("aenv-gc-{}", uuid::Uuid::now_v7().simple());
    if !acquire_lease(repository, &holder, now).await? {
        debug!("store GC lease held by another runner; skipping pass");
        return Ok(StorageGcReport::default());
    }
    let result = mark_and_sweep(repository, pins, grace_secs, dry_run, now).await;
    if let Err(error) = release_lease(repository, &holder).await {
        warn!(%error, "failed to release store GC lease; it will expire on its own");
    }
    result
}

async fn mark_and_sweep<R>(
    repository: &R,
    pins: &GcPins,
    grace_secs: u64,
    dry_run: bool,
    now: i64,
) -> RepositoryResult<StorageGcReport>
where
    R: Repository + ?Sized,
{
    let mut report = StorageGcReport {
        lease_held: true,
        ..StorageGcReport::default()
    };
    let grace_ms = (grace_secs as i64).saturating_mul(1000);

    // ── Mark ─────────────────────────────────────────────────────────
    let aliases = repository
        .read_documents(DocumentCollection::VolumeAliases)
        .await?;
    let records = list_all_volumes(repository).await?;
    let mut records_by_id: HashMap<String, VolumeRecord> = HashMap::new();
    for record in records {
        records_by_id.insert(record.id.clone(), record);
    }

    // An alias whose name equals the record's own name is the identity claim
    // written by create_volume, not an external head alias; it does not keep
    // the volume reachable for GC purposes.
    let mut live_volumes: HashSet<String> = HashSet::new();
    for (alias, bytes) in &aliases {
        let Ok(target) = serde_json::from_slice::<String>(bytes) else {
            warn!(alias = %alias, "ignoring unreadable volume alias during GC");
            continue;
        };
        match records_by_id.get(&target) {
            Some(record) if record.name != *alias => {
                live_volumes.insert(record.id.clone());
            }
            Some(_) | None => {}
        }
    }
    for record in records_by_id.values() {
        if pinned(record) {
            live_volumes.insert(record.id.clone());
        }
    }
    live_volumes.extend(pins.volume_ids.iter().cloned());

    // An unpublished chain roots its ancestors: the head is still being
    // reconciled, and each record it descends from names the parent it was
    // built from. Published records are self-contained — `backing_layers`
    // carries the full stack — so walking their lineage would keep a
    // compacted-away chain alive forever.
    let unpublished: Vec<String> = live_volumes
        .iter()
        .filter(|volume_id| {
            records_by_id
                .get(*volume_id)
                .is_some_and(|record| record.publish_state != VolumePublishState::Published)
        })
        .cloned()
        .collect();
    for volume_id in unpublished {
        let Some(mut record) = records_by_id.get(&volume_id) else {
            continue;
        };
        while record.publish_state != VolumePublishState::Published {
            let Some(parent) = record.parent_volume_id.as_deref() else {
                break;
            };
            live_volumes.insert(parent.to_owned());
            match records_by_id.get(parent) {
                Some(parent_record) => record = parent_record,
                None => break,
            }
        }
    }

    let mut live_layers: HashSet<String> = HashSet::new();
    for volume_id in &live_volumes {
        if let Some(record) = records_by_id.get(volume_id) {
            live_layers.extend(record_layers(record).map(str::to_owned));
        }
    }
    live_layers.extend(pins.layer_digests.iter().cloned());
    for pin in stored_pins(repository, now).await? {
        live_layers.extend(pin.layers);
        if let Some(volume_id) = pin.volume_id {
            live_volumes.insert(volume_id);
        }
    }

    // Snapshot and template records root the managed layers of their committed
    // payload: rootfs, attached drives, volume snapshots, and memory layers.
    for snapshot in list_snapshots(repository).await? {
        if let Some(committed) = snapshot.committed.as_ref() {
            collect_snapshot_layers(committed, &mut live_layers);
        }
    }
    report.marked_layers = live_layers.len() as u64;

    // ── Discover unreferenced objects ────────────────────────────────
    let store_layers = repository.list_managed_layers().await?;
    let unreferenced_layers: Vec<(String, u64)> = store_layers
        .iter()
        .filter(|(digest, _)| !live_layers.contains(digest))
        .map(|(digest, size)| (digest.clone(), *size))
        .collect();
    report.unreferenced_layers = unreferenced_layers.len() as u64;

    let candidate_volumes: HashSet<String> = records_by_id
        .values()
        .filter(|record| !live_volumes.contains(&record.id) && gc_candidate(record))
        .map(|record| record.id.clone())
        .collect();

    let observed_layers: HashMap<String, i64> = unreferenced_layers
        .iter()
        .map(|(digest, _)| (digest.clone(), now))
        .collect();
    let observed_volumes: HashMap<String, i64> = candidate_volumes
        .iter()
        .map(|volume_id| (volume_id.clone(), now))
        .collect();

    let state = if dry_run {
        read_tracking(repository).await?.0
    } else {
        // Never sweep on timestamps we failed to persist: a stale read could
        // make freshly-seen objects look grace-expired.
        write_tracking(repository, &observed_layers, &observed_volumes).await?
    };

    // ── Sweep ────────────────────────────────────────────────────────
    let layer_sizes: HashMap<&str, u64> = unreferenced_layers
        .iter()
        .map(|(digest, size)| (digest.as_str(), *size))
        .collect();
    let mut deletable_layers: Vec<String> = state
        .unreferenced_layers
        .iter()
        .filter(|(digest, first_seen)| {
            now.saturating_sub(**first_seen) >= grace_ms
                && layer_sizes.contains_key(digest.as_str())
        })
        .map(|(digest, _)| digest.clone())
        .collect();
    deletable_layers.sort();
    for digest in &deletable_layers {
        if dry_run {
            report.deleted_layers += 1;
            report.bytes_freed += layer_sizes.get(digest.as_str()).copied().unwrap_or(0);
            continue;
        }
        match repository.delete_managed_layer(digest).await {
            Ok(()) => {
                report.deleted_layers += 1;
                report.bytes_freed += layer_sizes.get(digest.as_str()).copied().unwrap_or(0);
            }
            Err(error) => {
                warn!(
                    digest = %digest,
                    %error,
                    "store GC failed to delete managed layer; will retry next pass"
                );
            }
        }
    }

    let mut deletable_volumes: Vec<String> = state
        .unreferenced_volumes
        .iter()
        .filter(|(volume_id, first_seen)| {
            now.saturating_sub(**first_seen) >= grace_ms && candidate_volumes.contains(*volume_id)
        })
        .map(|(volume_id, _)| volume_id.clone())
        .collect();
    deletable_volumes.sort();
    for volume_id in &deletable_volumes {
        if dry_run {
            report.deleted_volumes += 1;
            continue;
        }
        match repository.delete_volume(volume_id).await {
            Ok(()) => {
                report.deleted_volumes += 1;
            }
            Err(
                error @ (RepositoryError::InvalidRequest { .. }
                | RepositoryError::VolumeNotFound { .. }),
            ) => {
                // Reserved or removed between mark and sweep; safe to skip.
                debug!(volume_id = %volume_id, %error, "store GC skipped volume");
            }
            Err(error) => {
                warn!(
                    volume_id = %volume_id,
                    %error,
                    "store GC failed to delete volume; will retry next pass"
                );
            }
        }
    }

    Ok(report)
}

async fn list_snapshots<R>(repository: &R) -> RepositoryResult<Vec<SnapshotRecord>>
where
    R: Repository + ?Sized,
{
    repository.list(SnapshotListFilter::matches_all()).await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::repository::{BlobBody, BlobKey, BlobLocation, DocumentUpdate};
    use crate::snapshot::{CommittedAttachedDrive, SnapshotVolume};
    use crate::types::{ManagedLayer, VolumeMode};

    /// Minimal in-memory repository: documents and managed layers only, which
    /// is everything the GC driver and the volume catalog need.
    #[derive(Default)]
    struct InMemoryRepository {
        documents: Mutex<BTreeMap<String, Vec<u8>>>,
        layers: Mutex<BTreeMap<String, u64>>,
    }

    impl InMemoryRepository {
        fn add_layer(&self, digest: &str, size: u64) {
            self.layers.lock().unwrap().insert(digest.to_owned(), size);
        }

        fn has_layer(&self, digest: &str) -> bool {
            self.layers.lock().unwrap().contains_key(digest)
        }

        fn alias(&self, name: &str, volume_id: &str) {
            self.documents.lock().unwrap().insert(
                DocumentKey::VolumeAlias(name.to_owned()).path(),
                serde_json::to_vec(volume_id).unwrap(),
            );
        }

        fn unalias(&self, name: &str) {
            self.documents
                .lock()
                .unwrap()
                .remove(&DocumentKey::VolumeAlias(name.to_owned()).path());
        }
    }

    #[async_trait]
    impl Repository for InMemoryRepository {
        async fn put_blob(&self, _key: &BlobKey, _body: BlobBody<'_>) -> RepositoryResult<()> {
            Err(RepositoryError::Unsupported {
                feature: "in-memory blobs".to_owned(),
            })
        }

        fn locate_blob(&self, _key: &BlobKey) -> RepositoryResult<BlobLocation> {
            Err(RepositoryError::Unsupported {
                feature: "in-memory blobs".to_owned(),
            })
        }

        async fn get_document(&self, key: DocumentKey) -> RepositoryResult<Option<Vec<u8>>> {
            Ok(self.documents.lock().unwrap().get(&key.path()).cloned())
        }

        async fn put_document(&self, key: DocumentKey, bytes: Vec<u8>) -> RepositoryResult<()> {
            self.documents.lock().unwrap().insert(key.path(), bytes);
            Ok(())
        }

        async fn update_document(
            &self,
            key: DocumentKey,
            update: DocumentUpdate,
        ) -> RepositoryResult<Option<Vec<u8>>> {
            let mut documents = self.documents.lock().unwrap();
            let path = key.path();
            let current = documents.get(&path).cloned();
            match update(current.as_deref())? {
                DocumentChange::Keep => {}
                DocumentChange::Put(bytes) => {
                    documents.insert(path, bytes);
                }
                DocumentChange::Delete => {
                    documents.remove(&path);
                }
            }
            Ok(current)
        }

        async fn delete_document(&self, key: DocumentKey) -> RepositoryResult<()> {
            self.documents.lock().unwrap().remove(&key.path());
            Ok(())
        }

        async fn list_documents(
            &self,
            collection: DocumentCollection,
            after: Option<&str>,
            limit: usize,
        ) -> RepositoryResult<Vec<String>> {
            let prefix = collection.prefix();
            let mut ids: Vec<String> = self
                .documents
                .lock()
                .unwrap()
                .keys()
                .filter_map(|path| path.strip_prefix(prefix))
                .filter_map(|name| collection.id_from_file_name(name))
                .filter(|id| after.is_none_or(|after| *id > after))
                .map(str::to_owned)
                .collect();
            ids.sort_unstable();
            ids.truncate(limit);
            Ok(ids)
        }

        async fn read_documents(
            &self,
            collection: DocumentCollection,
        ) -> RepositoryResult<Vec<(String, Vec<u8>)>> {
            let prefix = collection.prefix();
            let documents = self.documents.lock().unwrap();
            let mut read: Vec<(String, Vec<u8>)> = documents
                .iter()
                .filter_map(|(path, bytes)| {
                    let name = path.strip_prefix(prefix)?;
                    let id = collection.id_from_file_name(name)?;
                    Some((id.to_owned(), bytes.clone()))
                })
                .collect();
            read.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(read)
        }

        async fn list_managed_layers(&self) -> RepositoryResult<Vec<(String, u64)>> {
            Ok(self
                .layers
                .lock()
                .unwrap()
                .iter()
                .map(|(digest, size)| (digest.clone(), *size))
                .collect())
        }

        async fn delete_managed_layer(&self, digest: &str) -> RepositoryResult<()> {
            self.layers.lock().unwrap().remove(digest);
            Ok(())
        }
    }

    fn volume(id: &str, gc_when_unaliased: bool, digests: &[&str]) -> VolumeRecord {
        VolumeRecord {
            id: id.to_owned(),
            name: id.to_owned(),
            mode: VolumeMode::Exclusive,
            size_mb: 1024,
            status: VolumeStatus::Ready,
            reserved_by_sandbox_id: None,
            backing_image_config: None,
            backing_layers: digests
                .iter()
                .map(|digest| {
                    OverlaybdLayerRef::Managed(ManagedLayer {
                        digest: (*digest).to_owned(),
                        size: 10,
                        uuid: None,
                    })
                })
                .collect(),
            read_only_mounts: Vec::new(),
            gc_when_unaliased,
            deleting: false,
            parent_volume_id: None,
            publish_state: VolumePublishState::Published,
        }
    }

    async fn create(repository: &InMemoryRepository, record: VolumeRecord) {
        repository
            .create_volume(record)
            .await
            .expect("create volume record");
    }

    #[tokio::test]
    async fn sweeps_unreferenced_layers_and_opted_in_volumes() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:aaa", 10);
        repository.add_layer("sha256:bbb", 20);
        repository.add_layer("sha256:ccc", 30);
        let mut kept = volume("vol_keep", false, &["sha256:aaa"]);
        kept.name = "keep".to_owned();
        create(&repository, kept).await;
        let mut dropped = volume("vol_drop", true, &["sha256:bbb"]);
        dropped.name = "drop".to_owned();
        create(&repository, dropped).await;
        repository.alias("head", "vol_keep");

        let report = run(&repository, &GcPins::default(), 0, false, 1_000)
            .await
            .expect("gc pass");

        assert!(report.lease_held);
        // Only the alias target's layer is live: the opted-in volume is not
        // referenced, so its layer and the orphan are collectable.
        assert_eq!(report.marked_layers, 1);
        assert_eq!(report.unreferenced_layers, 2);
        assert_eq!(report.deleted_layers, 2);
        assert_eq!(report.deleted_volumes, 1);
        assert_eq!(report.bytes_freed, 50);
        assert!(!repository.has_layer("sha256:bbb"));
        assert!(!repository.has_layer("sha256:ccc"));
        assert!(repository.has_layer("sha256:aaa"));
        assert!(repository.get_volume("vol_drop").await.unwrap().is_none());

        // Tracking drops objects that disappeared from the store.
        let second = run(&repository, &GcPins::default(), 0, false, 2_000)
            .await
            .expect("second gc pass");
        assert_eq!(second.unreferenced_layers, 0);
        assert_eq!(second.deleted_layers, 0);
    }

    #[tokio::test]
    async fn alias_target_keeps_its_ancestor_chain_alive() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:parent", 10);
        repository.add_layer("sha256:child", 20);
        let parent = volume("vol_parent", true, &["sha256:parent"]);
        let mut child = volume("vol_child", true, &["sha256:child"]);
        child.parent_volume_id = Some("vol_parent".to_owned());
        child.publish_state = VolumePublishState::Pending;
        create(&repository, parent).await;
        create(&repository, child).await;
        repository.alias("head", "vol_child");

        let report = run(&repository, &GcPins::default(), 0, false, 1_000)
            .await
            .expect("gc pass");
        assert_eq!(report.marked_layers, 2);
        assert_eq!(report.deleted_layers, 0);
        assert_eq!(report.deleted_volumes, 0);
        assert!(repository.has_layer("sha256:parent"));

        // A pending chain stays rooted without an alias: it is still being
        // reconciled into the store.
        repository.unalias("head");
        let report = run(&repository, &GcPins::default(), 0, false, 2_000)
            .await
            .expect("gc pass without alias");
        assert_eq!(report.deleted_layers, 0);
        assert_eq!(report.deleted_volumes, 0);

        // Once reconciliation finishes (the pending record is gone), the
        // self-contained parent chain is collectable.
        repository.delete_volume("vol_child").await.unwrap();
        let report = run(&repository, &GcPins::default(), 0, false, 3_000)
            .await
            .expect("gc pass after reconcile");
        assert_eq!(report.deleted_layers, 2);
        assert_eq!(report.deleted_volumes, 1);
        assert!(repository.get_volume("vol_parent").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn pins_and_identity_aliases_do_not_keep_a_volume_reachable() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:pinned", 10);
        repository.add_layer("sha256:orphan", 20);
        let record = volume("vol_pinned", true, &["sha256:pinned"]);
        create(&repository, record).await;
        // A volume's own name alias is written by create_volume and must not
        // count as an external head alias.
        let pins = GcPins {
            volume_ids: vec!["vol_pinned".to_owned()],
            layer_digests: vec!["sha256:pinned".to_owned()],
        };

        let report = run(&repository, &pins, 0, false, 1_000)
            .await
            .expect("gc pass");
        assert_eq!(report.marked_layers, 1);
        assert_eq!(report.deleted_layers, 1);
        assert_eq!(report.deleted_volumes, 0);
        assert!(repository.has_layer("sha256:pinned"));
        assert!(!repository.has_layer("sha256:orphan"));
    }

    #[tokio::test]
    async fn grace_period_holds_objects_for_a_later_pass() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:gone", 42);
        let record = volume("vol_gone", true, &[]);
        create(&repository, record).await;

        let first = run(&repository, &GcPins::default(), 3_600, false, 1_000)
            .await
            .expect("gc pass");
        assert_eq!(first.unreferenced_layers, 1);
        assert_eq!(first.deleted_layers, 0);
        assert_eq!(first.deleted_volumes, 0);
        assert!(repository.has_layer("sha256:gone"));

        let second = run(&repository, &GcPins::default(), 3_600, false, 3_601_000)
            .await
            .expect("gc pass after grace");
        assert_eq!(second.deleted_layers, 1);
        assert_eq!(second.deleted_volumes, 1);
        assert_eq!(second.bytes_freed, 42);
        assert!(!repository.has_layer("sha256:gone"));
    }

    #[tokio::test]
    async fn dry_run_reports_without_deleting_or_writing_tracking() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:gone", 42);
        // Pre-seed tracking so dry-run has a first-seen timestamp to judge.
        let state = GcTrackingState {
            unreferenced_layers: HashMap::from([("sha256:gone".to_owned(), 0)]),
            unreferenced_volumes: HashMap::new(),
        };
        repository
            .put_document(DocumentKey::GcTracking, serde_json::to_vec(&state).unwrap())
            .await
            .unwrap();

        let report = run(&repository, &GcPins::default(), 1, true, 10_000)
            .await
            .expect("dry-run gc pass");
        assert!(report.lease_held);
        assert_eq!(report.deleted_layers, 1);
        assert_eq!(report.bytes_freed, 42);
        assert!(repository.has_layer("sha256:gone"));
    }

    #[tokio::test]
    async fn a_live_lease_from_another_runner_skips_the_pass() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:gone", 42);
        repository
            .put_document(
                DocumentKey::GcLease,
                serde_json::to_vec(&GcLease {
                    holder_id: "other".to_owned(),
                    expires_at_unix_ms: 10_000,
                })
                .unwrap(),
            )
            .await
            .unwrap();

        let report = run(&repository, &GcPins::default(), 0, false, 1_000)
            .await
            .expect("gc pass");
        assert!(!report.lease_held);
        assert_eq!(report.deleted_layers, 0);
        assert!(repository.has_layer("sha256:gone"));

        // An expired lease is abandoned and the pass proceeds.
        let report = run(&repository, &GcPins::default(), 0, false, 20_000)
            .await
            .expect("gc pass after lease expiry");
        assert!(report.lease_held);
        assert_eq!(report.deleted_layers, 1);
        assert!(!repository.has_layer("sha256:gone"));
    }

    #[tokio::test]
    async fn unexpired_compaction_pins_keep_layers_alive() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:merged", 42);
        pin_objects(
            &repository,
            "vol_compacting",
            Some("vol_old"),
            &["sha256:merged".to_owned()],
        )
        .await
        .unwrap();

        let report = run(&repository, &GcPins::default(), 0, false, 1_000)
            .await
            .expect("gc pass");
        assert_eq!(report.marked_layers, 1);
        assert_eq!(report.deleted_layers, 0);
        assert!(repository.has_layer("sha256:merged"));

        unpin_objects(&repository, "vol_compacting").await.unwrap();
        let report = run(&repository, &GcPins::default(), 0, false, 2_000)
            .await
            .expect("gc pass after unpin");
        assert_eq!(report.deleted_layers, 1);
    }

    #[tokio::test]
    async fn expired_compaction_pins_are_ignored_and_removed() {
        let repository = InMemoryRepository::default();
        repository.add_layer("sha256:merged", 42);
        repository
            .put_document(
                DocumentKey::GcPin("vol_stale".to_owned()),
                serde_json::to_vec(&GcPinRecord {
                    volume_id: Some("vol_stale".to_owned()),
                    layers: vec!["sha256:merged".to_owned()],
                    expires_at_unix_ms: 500,
                })
                .unwrap(),
            )
            .await
            .unwrap();

        let report = run(&repository, &GcPins::default(), 0, false, 1_000)
            .await
            .expect("gc pass");
        assert_eq!(report.marked_layers, 0);
        assert_eq!(report.deleted_layers, 1);
        assert!(!repository.has_layer("sha256:merged"));
        assert!(repository
            .get_document(DocumentKey::GcPin("vol_stale".to_owned()))
            .await
            .unwrap()
            .is_none());
    }

    #[test]
    fn committed_snapshots_mark_every_managed_layer() {
        let mut committed = CommittedSnapshot::mock();
        committed.rootfs_layers = vec![OverlaybdLayerRef::Managed(ManagedLayer {
            digest: "sha256:rootfs".to_owned(),
            size: 1,
            uuid: None,
        })];
        committed.attached_drives = vec![CommittedAttachedDrive::Overlaybd {
            drive_id: "data".to_owned(),
            layers: vec![OverlaybdLayerRef::Managed(ManagedLayer {
                digest: "sha256:drive".to_owned(),
                size: 1,
                uuid: None,
            })],
            read_only: true,
            virtual_size: 1,
            mount_path: std::path::PathBuf::new(),
            sub_path: None,
        }];
        committed.volume_snapshots = vec![SnapshotVolume {
            mount_path: "/data".to_owned(),
            mode: VolumeMode::Exclusive,
            size_mb: 1,
            layers: vec![OverlaybdLayerRef::Managed(ManagedLayer {
                digest: "sha256:volume".to_owned(),
                size: 1,
                uuid: None,
            })],
        }];
        committed.memory_layers = vec![ManagedLayer {
            digest: "sha256:memory".to_owned(),
            size: 1,
            uuid: None,
        }];

        let mut digests = HashSet::new();
        collect_snapshot_layers(&committed, &mut digests);
        assert_eq!(
            digests,
            HashSet::from([
                "sha256:rootfs".to_owned(),
                "sha256:drive".to_owned(),
                "sha256:volume".to_owned(),
                "sha256:memory".to_owned(),
            ])
        );
    }

    #[tokio::test]
    async fn compaction_pins_are_serialized_with_camel_case_names() {
        let repository = InMemoryRepository::default();
        pin_objects(
            &repository,
            "vol_pin",
            Some("vol_parent"),
            &["sha256:x".to_owned()],
        )
        .await
        .unwrap();
        let bytes = repository
            .get_document(DocumentKey::GcPin("vol_pin".to_owned()))
            .await
            .unwrap()
            .expect("pin written");
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["volumeId"], "vol_parent");
        assert_eq!(value["layers"][0], "sha256:x");
        assert!(value["expiresAtUnixMs"].as_i64().unwrap() > 0);
    }
}
