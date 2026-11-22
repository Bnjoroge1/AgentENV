use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::Context;
use futures::{stream, StreamExt};
use tracing::{info, warn};

use super::backends::build_snapshot_backend;
use super::catalog::SnapshotCatalog;
use super::p2p::SnapshotP2pArtifact;
use super::publish::{spawn_startup_manifest, SnapshotPublication};
use super::resolver::SnapshotRuntimeResolver;
use super::types::SNAPSHOT_ARTIFACT_LAYOUT;
use crate::operation::UploadProgress;
use crate::p2p::P2pTransport;
use crate::repository::Repository;
use crate::snapshot::{
    ManagedLayer, OverlaybdLayerRef, RunnableSnapshot, SandboxSnapshotManifest, SnapshotAlias,
    SnapshotId, SnapshotListFilter, SnapshotPublicationStatus, SnapshotPublishMetadata,
    SnapshotRecord,
};

/// Concurrency limit for publishing snapshot artifacts to P2P after commit.
const SNAPSHOT_P2P_PUBLISH_CONCURRENCY: usize = 8;

fn managed_layer_uuids(layers: &[OverlaybdLayerRef]) -> HashSet<String> {
    layers
        .iter()
        .filter_map(|layer| match layer {
            OverlaybdLayerRef::Managed(managed) => managed.uuid.clone(),
            OverlaybdLayerRef::External(_) => None,
        })
        .collect()
}

fn managed_layer_uuids_from_managed(layers: &[ManagedLayer]) -> HashSet<String> {
    layers
        .iter()
        .filter_map(|layer| layer.uuid.clone())
        .collect()
}

/// Every layer digest the committed record references for one snapshot
/// subject (rootfs or one attached drive), managed and external alike.
fn committed_layer_digests(layers: &[OverlaybdLayerRef]) -> HashSet<String> {
    layers
        .iter()
        .map(|layer| match layer {
            OverlaybdLayerRef::Managed(managed) => managed.digest.clone(),
            OverlaybdLayerRef::External(external) => external.digest.clone(),
        })
        .collect()
}

fn committed_memory_layer_digests(layers: &[ManagedLayer]) -> HashSet<String> {
    layers.iter().map(|layer| layer.digest.clone()).collect()
}

#[derive(Clone)]
/// Coordinates committed snapshot lifecycle operations over repository-backed state.
///
/// Durable reachability of committed snapshots is owned entirely by the
/// [`Repository`] (PosixFS `managed-layers/`, OSS object storage, or the
/// source registry). The node-local overlaybd layer cache (`image-cache/commits/`)
/// is reclaimable - committed snapshots never pin it - so this manager records no
/// local image ref pins.
pub struct SnapshotManager {
    repository: Arc<dyn Repository>,
    runtime_resolver: Arc<dyn SnapshotRuntimeResolver>,
    p2p_transport: Option<Arc<dyn P2pTransport>>,
    /// Resolved runnables keyed by snapshot id, so repeated creates from the
    /// same template skip the repository read plus runtime resolution — which
    /// reopens the manifest, vm-state, and runtime-cache paths on every call.
    /// Measured: `openat` accounted for 99.8% of syscall time under a
    /// create-only load and capped creates at ~4.5k/s
    /// (docs/src/internals/load-testing.md §8).
    ///
    /// Entries are validated against the record's monotonic `revision`, so a
    /// rebuilt or replaced template misses even when both writes land in the
    /// same millisecond. Each entry pins node-local artifact files through
    /// the runnable's lease, so retention is bounded in bytes: entries are
    /// evicted least-recently-used once the cache exceeds
    /// `RUNNABLE_CACHE_CAPACITY` entries or the resolver's pinned-byte budget,
    /// so pins cannot grow past the artifact cache's size limit.
    runnable_cache: Arc<RwLock<HashMap<SnapshotId, CachedRunnable>>>,
    /// Stable identity recorded as the publisher on pending sandbox-snapshot
    /// records, so a restart sweep fails only publications this node owned.
    publisher_node_id: Option<String>,
    /// Upload progress of the publications this node runs, for the polls that
    /// ask how far a `publishing` snapshot is. In memory only: progress that
    /// outlives its process would describe an upload that no longer runs.
    publish_progress: Arc<RwLock<HashMap<SnapshotId, PublishTracking>>>,
}

/// One publication's upload counter and whether the publication ended.
struct PublishTracking {
    progress: Arc<UploadProgress>,
    finished: bool,
}

/// Finished publications kept readable once there are more entries than this.
const PUBLISH_PROGRESS_RETAINED: usize = 512;

/// One cached template resolution plus the record revision it came from.
struct CachedRunnable {
    /// `SnapshotRecord::revision` for the cached resolution.
    revision: u64,
    /// Artifact cache bytes pinned by `snapshot`'s lease.
    pinned_bytes: u64,
    /// Last hit time in cache-tick units, bumped without the write lock.
    last_used: std::sync::atomic::AtomicU64,
    snapshot: Arc<RunnableSnapshot>,
}

/// Templates are few and long-lived; the bound only exists so a node that
/// churns through many distinct templates cannot grow the cache without limit.
const RUNNABLE_CACHE_CAPACITY: usize = 256;

/// Fallback pinned-byte bound when the resolver cannot report its artifact
/// cache budget. Kept well under the cache's default so retained pins cannot
/// approach it.
const DEFAULT_RUNNABLE_CACHE_MAX_PINNED_BYTES: u64 = 1024 * 1024 * 1024;

/// Monotonic clock for runnable-cache recency. Atomic so cache hits stay on
/// the read lock; only eviction candidates consult `last_used` under the
/// write lock.
static RUNNABLE_CACHE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_runnable_cache_tick() -> u64 {
    RUNNABLE_CACHE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

impl SnapshotManager {
    /// Builds a manager using the configured repository backend.
    pub fn new(p2p_transport: Option<Arc<dyn P2pTransport>>) -> anyhow::Result<Self> {
        let (repository, runtime_resolver) = build_snapshot_backend(p2p_transport.clone())?;
        Ok(Self::from_parts(
            repository,
            runtime_resolver,
            p2p_transport,
        ))
    }

    /// Builds a manager from the given components.
    pub fn from_parts(
        repository: Arc<dyn Repository>,
        runtime_resolver: Arc<dyn SnapshotRuntimeResolver>,
        p2p_transport: Option<Arc<dyn P2pTransport>>,
    ) -> Self {
        Self {
            repository,
            runtime_resolver,
            p2p_transport,
            runnable_cache: Arc::new(RwLock::new(HashMap::new())),
            publish_progress: Arc::default(),
            publisher_node_id: None,
        }
    }

    /// Records `node_id` as the publisher on pending sandbox-snapshot records
    /// created through [`Self::begin_publication`].
    pub fn with_publisher_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.publisher_node_id = Some(node_id.into());
        self
    }

    /// Returns the configured durable repository so sibling resource catalogs
    /// can share the same PosixFS/OSS source of truth.
    pub fn repository(&self) -> Arc<dyn Repository> {
        Arc::clone(&self.repository)
    }

    /// Writes the durable pending record a sandbox-capture publication is
    /// tracked by, before its layers exist in the repository. A poll answers
    /// `publishing` from this record while the detached publication runs.
    ///
    /// Fails fast when the id is already taken or the alias belongs to a live
    /// snapshot, the same errors a synchronous publish reports up front.
    pub async fn begin_publication(
        &self,
        metadata: &SnapshotPublishMetadata,
    ) -> crate::repository::RepositoryResult<SnapshotRecord> {
        let pending = SnapshotRecord::sandbox_publishing(metadata, self.publisher_node_id.clone());
        self.repository.create(pending).await
    }

    /// Starts counting the upload of publication `id`; run its upload inside
    /// [`crate::operation::scope_upload`] with the returned counter.
    pub fn track_publication(&self, id: &SnapshotId) -> Arc<UploadProgress> {
        let progress = Arc::new(UploadProgress::default());
        let mut tracked = self
            .publish_progress
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if tracked.len() >= PUBLISH_PROGRESS_RETAINED {
            tracked.retain(|_, entry| !entry.finished);
        }
        tracked.insert(
            id.clone(),
            PublishTracking {
                progress: Arc::clone(&progress),
                finished: false,
            },
        );
        progress
    }

    /// The upload of publication `id` ended, successfully or not; its final
    /// count stays readable for a while.
    pub fn finish_publication_tracking(&self, id: &SnapshotId) {
        let mut tracked = self
            .publish_progress
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = tracked.get_mut(id) {
            entry.finished = true;
        }
    }

    /// `(uploaded, total)` bytes of publication `id`, when this node ran it
    /// since it started.
    pub fn publication_progress(&self, id: &SnapshotId) -> Option<(u64, u64)> {
        self.publish_progress
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|entry| entry.progress.snapshot())
    }

    /// Marks the pending publication `id` as failed with `error` visible to
    /// polls. A no-op once the record committed or disappeared.
    pub async fn fail_publication(
        &self,
        id: &SnapshotId,
        error: String,
    ) -> crate::repository::RepositoryResult<()> {
        self.repository.mark_publication_error(id, error).await
    }

    /// Fails pending publications owned by this node. Publications cannot
    /// resume after a restart: their layer bytes live only in the dead
    /// process's capture root, so the record would sit in `publishing`
    /// forever and a poll would never finish.
    ///
    /// Records published by other live nodes are left alone: the publisher
    /// identity stored by [`Self::begin_publication`] scopes the sweep. A
    /// record with no publisher identity at all is also failed here rather
    /// than skipped: every node that ships this recovery sweep always
    /// configures an identity (`server.rs` sets one unconditionally), so no
    /// node will ever again write `publisher_node_id: None` and no future
    /// sweep could claim it as its own by matching identities. Leaving it
    /// `publishing` would hang every poll on it forever, exactly the bug
    /// this recovery exists to prevent.
    pub async fn fail_interrupted_publications(&self) -> anyhow::Result<u64> {
        let records = self
            .repository
            .list(SnapshotListFilter::sandbox_snapshots(None, None))
            .await
            .context("list sandbox snapshot records for publication recovery")?;
        let mut failed = 0u64;
        for record in records {
            let Some(publication) = record.publication.as_ref() else {
                continue;
            };
            let owned_by_this_node = match publication.publisher_node_id.as_ref() {
                Some(publisher) => Some(publisher) == self.publisher_node_id.as_ref(),
                None => true,
            };
            if record.committed.is_some()
                || publication.status != SnapshotPublicationStatus::Publishing
                || !owned_by_this_node
            {
                continue;
            }
            self.repository
                .mark_publication_error(
                    &record.id,
                    "snapshot publication interrupted by server restart".to_string(),
                )
                .await
                .with_context(|| {
                    format!("fail interrupted snapshot publication '{}'", record.id)
                })?;
            info!(snapshot_id = %record.id, "failed snapshot publication interrupted by server restart");
            failed += 1;
        }
        Ok(failed)
    }

    pub async fn create(
        &self,
        record: SnapshotRecord,
    ) -> crate::repository::RepositoryResult<SnapshotRecord> {
        self.repository.create(record).await
    }

    #[tracing::instrument(skip(self, metadata, manifest, recording), fields(snapshot_id = %metadata.id))]
    pub async fn publish(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
        recording: Option<crate::snapshot::StartupRecording>,
    ) -> crate::repository::RepositoryResult<SnapshotRecord> {
        self.publish_with_recording(metadata, manifest, recording)
            .await
    }

    /// Publishes into the repository, then starts the startup-manifest
    /// continuation and best-effort P2P publication. A failed publish drops
    /// `recording`, whose recorder keeps its own capture lease.
    async fn publish_with_recording(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
        recording: Option<crate::snapshot::StartupRecording>,
    ) -> crate::repository::RepositoryResult<SnapshotRecord> {
        let publication = self
            .repository
            .publish_with_local_layers(metadata, manifest.clone())
            .await?;
        if let Some(recording) = recording {
            spawn_startup_manifest(
                Arc::clone(&self.repository),
                publication.record.id.clone(),
                recording,
            );
        }
        self.publish_p2p_artifacts(&publication, &manifest).await;
        Ok(publication.record)
    }

    /// Best effort attempt to publish snapshot artifacts to P2P.
    #[tracing::instrument(skip(self, publication, manifest), fields(snapshot_id = %publication.record.id))]
    async fn publish_p2p_artifacts(
        &self,
        publication: &SnapshotPublication,
        manifest: &SandboxSnapshotManifest,
    ) {
        let Some(transport) = self.p2p_transport.as_ref() else {
            return;
        };
        let record = &publication.record;
        let snapshot_id = &record.id;
        let Some(committed) = record.committed.as_ref() else {
            return;
        };

        // Prepare the manifest and VM state.
        let manifest_bytes = serde_json::to_vec(manifest).expect("manifest should serialize");
        let mut artifacts = vec![
            SnapshotP2pArtifact::fixed(
                snapshot_id,
                SNAPSHOT_ARTIFACT_LAYOUT.vm_state,
                manifest.vm_state.path.clone(),
            ),
            SnapshotP2pArtifact::bytes(
                snapshot_id,
                SNAPSHOT_ARTIFACT_LAYOUT.firecracker_manifest,
                manifest_bytes,
            ),
        ];

        // Uploaded descriptors describe the committed bytes, including compressed
        // and dense-exported layers. Keep their files alive until P2P copies finish.
        artifacts.extend(publication.local_layers.iter().map(|layer| {
            SnapshotP2pArtifact::content_addressed_overlaybd_layer(
                layer.path(),
                layer.digest(),
                layer.size(),
            )
        }));

        // Collect any overlaybd layers referenced by this snapshot's runtime images.
        let rootfs_uuids = managed_layer_uuids(&committed.rootfs_layers);
        let rootfs_digests = committed_layer_digests(&committed.rootfs_layers);
        artifacts.extend(SnapshotP2pArtifact::local_overlaybd_layers(
            &manifest.rootfs.image_config_path,
            &rootfs_digests,
            &rootfs_uuids,
        ));
        let memory_uuids = managed_layer_uuids_from_managed(&committed.memory_layers);
        let memory_digests = committed_memory_layer_digests(&committed.memory_layers);
        artifacts.extend(SnapshotP2pArtifact::local_overlaybd_layers(
            &manifest.memory.image_config_path,
            &memory_digests,
            &memory_uuids,
        ));
        for drive in &manifest.attached_drives {
            let (drive_digests, drive_uuids) = committed
                .attached_drives
                .iter()
                .find_map(|committed_drive| match committed_drive {
                    crate::snapshot::CommittedAttachedDrive::Overlaybd {
                        drive_id, layers, ..
                    } if drive_id == &drive.drive_id => Some((
                        committed_layer_digests(layers.as_slice()),
                        managed_layer_uuids(layers.as_slice()),
                    )),
                    _ => None,
                })
                .unwrap_or_default();
            artifacts.extend(SnapshotP2pArtifact::local_overlaybd_layers(
                &drive.image_config_path,
                &drive_digests,
                &drive_uuids,
            ));
        }

        // An unchanged local layer may appear in both the uploads and image config.
        let mut keys = HashSet::new();
        artifacts.retain(|artifact| keys.insert(artifact.key.clone()));

        // Publish all artifacts concurrently, but don't fail if any individual artifact fails to publish.
        stream::iter(artifacts)
            .for_each_concurrent(SNAPSHOT_P2P_PUBLISH_CONCURRENCY, |artifact| async move {
                if let Err(error) = artifact.publish(transport).await {
                    warn!(
                        key = %artifact.key,
                        source = %artifact.source,
                        error = %error,
                        "failed to publish snapshot artifact to P2P"
                    );
                }
            })
            .await;
    }

    /// Loads a snapshot record by id or alias.
    pub async fn get(
        &self,
        id_or_alias: impl AsRef<str>,
    ) -> anyhow::Result<Option<SnapshotRecord>> {
        self.repository
            .get(id_or_alias.as_ref())
            .await
            .with_context(|| {
                format!(
                    "load committed snapshot '{}' through repository",
                    id_or_alias.as_ref()
                )
            })
    }

    /// Lists snapshot records that match the given filter.
    pub async fn list(&self, filter: SnapshotListFilter) -> anyhow::Result<Vec<SnapshotRecord>> {
        self.repository
            .list(filter)
            .await
            .context("list committed snapshots through repository")
    }

    /// Deletes a snapshot by id or alias.
    ///
    /// Returns `Ok(())` on success. The operation is idempotent:
    /// if the snapshot does not exist, it is still considered success.
    pub async fn delete(&self, id_or_alias: impl AsRef<str>) -> anyhow::Result<()> {
        self.repository
            .delete(id_or_alias.as_ref())
            .await
            .with_context(|| {
                format!(
                    "delete snapshot '{}' through repository",
                    id_or_alias.as_ref()
                )
            })
    }

    /// Resolves an alias to its committed snapshot id.
    pub async fn resolve_committed_alias(&self, alias: &str) -> anyhow::Result<Option<SnapshotId>> {
        self.repository.resolve_alias(alias).await.with_context(|| {
            format!("resolve committed snapshot alias '{alias}' through repository")
        })
    }

    /// Resolves a committed snapshot into node-local runnable artifact paths.
    pub async fn resolve_runnable(
        &self,
        snapshot: SnapshotRecord,
    ) -> anyhow::Result<RunnableSnapshot> {
        self.runtime_resolver
            .resolve(Arc::new(snapshot))
            .await
            .context("resolve committed snapshot into runnable runtime paths")
    }

    /// Loads a committed snapshot and immediately resolves it into runnable state.
    #[tracing::instrument(
        skip(self, id_or_alias),
        fields(snapshot_ref = %id_or_alias.as_ref())
    )]
    pub async fn load_runnable(
        &self,
        id_or_alias: impl AsRef<str>,
    ) -> anyhow::Result<Option<Arc<RunnableSnapshot>>> {
        let Some(record) = self.get(id_or_alias.as_ref()).await? else {
            return Ok(None);
        };
        let cache_key = record.id.clone();
        let revision = record.revision;

        if let Some(cached) = self
            .runnable_cache
            .read()
            .expect("runnable cache lock poisoned")
            .get(&cache_key)
        {
            if cached.revision == revision {
                cached.last_used.store(
                    next_runnable_cache_tick(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                return Ok(Some(Arc::clone(&cached.snapshot)));
            }
        }

        let resolved = Arc::new(self.resolve_runnable(record).await?);
        let pinned_bytes = resolved.pinned_bytes();
        let pinned_budget = self
            .runtime_resolver
            .pinned_budget_bytes()
            .unwrap_or(DEFAULT_RUNNABLE_CACHE_MAX_PINNED_BYTES);
        // A resolution that alone exceeds the pinned-byte budget is never
        // cached: retaining it would defeat the bound.
        if pinned_bytes <= pinned_budget {
            let mut cache = self
                .runnable_cache
                .write()
                .expect("runnable cache lock poisoned");
            // Replacing the entry drops the previous revision's lease,
            // unpinning its artifacts even without an explicit eviction.
            cache.insert(
                cache_key.clone(),
                CachedRunnable {
                    revision,
                    pinned_bytes,
                    last_used: std::sync::atomic::AtomicU64::new(next_runnable_cache_tick()),
                    snapshot: Arc::clone(&resolved),
                },
            );
            let mut total_pinned: u64 = cache.values().map(|entry| entry.pinned_bytes).sum();
            // Evict least-recently-used entries until both bounds hold; a
            // dropped entry releases its lease and unpins its files.
            while cache.len() > RUNNABLE_CACHE_CAPACITY || total_pinned > pinned_budget {
                let Some(oldest_key) = cache
                    .iter()
                    .filter(|(key, _)| **key != cache_key)
                    .min_by_key(|(_, entry)| {
                        entry.last_used.load(std::sync::atomic::Ordering::Relaxed)
                    })
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                if let Some(removed) = cache.remove(&oldest_key) {
                    total_pinned = total_pinned.saturating_sub(removed.pinned_bytes);
                }
            }
        }
        Ok(Some(resolved))
    }

    /// Atomically transitions one template build from waiting to building.
    pub async fn try_start_build(
        &self,
        id: &SnapshotId,
    ) -> crate::repository::RepositoryResult<SnapshotRecord> {
        self.repository.try_start_build(id).await
    }

    /// Marks one template build as failed.
    pub async fn mark_build_error(
        &self,
        id: &SnapshotId,
        reason: crate::snapshot::TemplateBuildErrorReason,
    ) -> crate::repository::RepositoryResult<()> {
        self.repository.mark_build_error(id, reason).await
    }

    /// Moves template `alias` from build `old` to its replacement `new` and
    /// supersedes `old`; see [`SnapshotCatalog::replace_template_alias`].
    pub async fn replace_template_alias(
        &self,
        alias: &SnapshotAlias,
        old: &SnapshotId,
        new: &SnapshotId,
    ) -> crate::repository::RepositoryResult<()> {
        self.repository
            .replace_template_alias(alias, old, new)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlaybd::layer_key_from_digest;
    use crate::p2p::mock::MockTransport;
    use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};
    use crate::snapshot::mock::write_mock_built_artifacts;
    use crate::snapshot::p2p::fixed_artifact_key;
    use crate::snapshot::{
        SnapshotAlias, SnapshotId, SnapshotPublicationStatus, SnapshotPublishMetadata,
        SnapshotPublishSource, SnapshotRecord,
    };
    use std::path::Path;
    use tempfile::TempDir;

    fn test_manager(root: &Path) -> SnapshotManager {
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: root.join("repository"),
            cache_root: Some(root.join("runtime-cache")),
            runtime_cache_root: Some(root.join("runtime-cache").join("runtime")),
        })
        .expect("posix backend");
        let (repository, runtime_resolver) = backend.into_parts();
        SnapshotManager::from_parts(repository, runtime_resolver, None)
    }

    async fn seed_built_snapshot(manager: &SnapshotManager, snapshot_id: SnapshotId, alias: &str) {
        let workspace = TempDir::new().expect("tempdir should exist");
        let (_, _, manifest) =
            write_mock_built_artifacts(workspace.path()).expect("mock artifacts should write");
        let metadata = SnapshotPublishMetadata {
            id: snapshot_id,
            alias: Some(SnapshotAlias::parse(alias).expect("alias should parse")),
            ..SnapshotPublishMetadata::mock()
        };
        manager
            .publish(metadata, manifest, None)
            .await
            .expect("seed publish should work");
    }

    struct LeaseProbe(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for LeaseProbe {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A recording whose recorder holds a capture lease until `release` fires.
    fn pending_recording() -> (
        crate::snapshot::StartupRecording,
        tokio::sync::oneshot::Sender<()>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let recording = crate::snapshot::StartupRecording::spawn_with_capture_lease(
            async move {
                let _ = wait.await;
                None
            },
            Arc::new(LeaseProbe(Arc::clone(&dropped))),
        );
        (recording, release, dropped)
    }

    async fn wait_for_lease_release(dropped: &std::sync::atomic::AtomicBool) {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("recorder release");
    }

    #[tokio::test]
    async fn failed_publish_keeps_capture_lease_until_pending_recorder_finishes() {
        let tempdir = TempDir::new().unwrap();
        let manager = test_manager(tempdir.path());
        let (_, _, mut manifest) = write_mock_built_artifacts(tempdir.path()).unwrap();
        manifest.vm_state.path = tempdir.path().join("missing-vm-state");
        let (recording, release, dropped) = pending_recording();
        assert!(manager
            .publish(SnapshotPublishMetadata::mock(), manifest, Some(recording))
            .await
            .is_err());
        assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
        release.send(()).unwrap();
        wait_for_lease_release(&dropped).await;
    }

    #[tokio::test]
    async fn cancelled_publish_keeps_capture_lease_until_pending_recorder_finishes() {
        let tempdir = TempDir::new().unwrap();
        let manager = test_manager(tempdir.path());
        let (_, _, manifest) = write_mock_built_artifacts(tempdir.path()).unwrap();
        let (recording, release, dropped) = pending_recording();
        let publish = manager.publish(SnapshotPublishMetadata::mock(), manifest, Some(recording));
        // Cancel before the first poll; the recorder is already detached.
        drop(publish);
        assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
        release.send(()).unwrap();
        wait_for_lease_release(&dropped).await;
    }

    #[tokio::test]
    async fn repository_management_methods_delegate_to_committed_store() {
        let tempdir = TempDir::new().expect("tempdir should exist");
        let manager = test_manager(tempdir.path());
        let snapshot_id = SnapshotId::generate();
        seed_built_snapshot(&manager, snapshot_id.clone(), "managed").await;

        let resolved = manager
            .resolve_committed_alias("managed")
            .await
            .expect("resolve alias should work");
        assert_eq!(resolved, Some(snapshot_id.clone()));

        let loaded = manager
            .get("managed")
            .await
            .expect("load should work")
            .expect("snapshot should exist");
        assert_eq!(loaded.id, snapshot_id);

        let listed = manager
            .list(SnapshotListFilter::matches_all())
            .await
            .expect("list should work");
        assert_eq!(listed.len(), 1);

        manager.delete("managed").await.expect("delete should work");
        assert!(manager
            .get("managed")
            .await
            .expect("load after delete should work")
            .is_none());
    }

    #[tokio::test]
    async fn recovery_configured_with_a_node_identity_fails_ownerless_publications() {
        // Mirrors `server.rs`, which always configures a node identity
        // before running recovery; a manager left with `publisher_node_id:
        // None` would not exercise the configuration that actually ships.
        let tempdir = TempDir::new().expect("tempdir should exist");
        let manager = test_manager(tempdir.path()).with_publisher_node_id("node-a");

        let sandbox_metadata = |id: SnapshotId| SnapshotPublishMetadata {
            id,
            source: SnapshotPublishSource::Sandbox {
                source_sandbox_id: "src-sandbox".to_string(),
                source_sandbox_metadata: None,
            },
            ..SnapshotPublishMetadata::mock()
        };

        let own = sandbox_metadata(SnapshotId::generate());
        manager
            .begin_publication(&own)
            .await
            .expect("begin own publication");

        let foreign_record = SnapshotRecord::sandbox_publishing(
            &sandbox_metadata(SnapshotId::generate()),
            Some("node-b".to_string()),
        );
        let foreign_id = foreign_record.id.clone();
        manager
            .repository()
            .create(foreign_record)
            .await
            .expect("seed foreign record");

        // No node will ever again write a publisher-less record, and no
        // future sweep could match one by identity, so it must be failed
        // too instead of being left to hang every poll forever.
        let ownerless_record =
            SnapshotRecord::sandbox_publishing(&sandbox_metadata(SnapshotId::generate()), None);
        let ownerless_id = ownerless_record.id.clone();
        manager
            .repository()
            .create(ownerless_record)
            .await
            .expect("seed ownerless record");

        let failed = manager
            .fail_interrupted_publications()
            .await
            .expect("recovery sweep should work");
        assert_eq!(
            failed, 2,
            "this node's own and the ownerless record are failed"
        );

        let own_after = manager
            .get(own.id.to_string())
            .await
            .unwrap()
            .expect("own record remains");
        assert_eq!(
            own_after.publication.unwrap().status,
            SnapshotPublicationStatus::Failed
        );

        let ownerless_after = manager
            .get(ownerless_id.to_string())
            .await
            .unwrap()
            .expect("ownerless record remains");
        assert_eq!(
            ownerless_after.publication.unwrap().status,
            SnapshotPublicationStatus::Failed
        );

        let foreign_after = manager
            .get(foreign_id.to_string())
            .await
            .unwrap()
            .expect("foreign record remains");
        assert_eq!(
            foreign_after.publication.unwrap().status,
            SnapshotPublicationStatus::Publishing
        );
    }

    #[tokio::test]
    async fn load_runnable_uses_committed_snapshot_and_runtime_resolution() {
        let tempdir = TempDir::new().expect("tempdir should exist");
        let manager = test_manager(tempdir.path());
        let snapshot_id = SnapshotId::generate();
        seed_built_snapshot(&manager, snapshot_id.clone(), "runnable").await;

        let runnable = manager
            .load_runnable("runnable")
            .await
            .expect("load runnable should work")
            .expect("runnable snapshot should exist");

        assert_eq!(runnable.record().id, snapshot_id);
        assert!(runnable.manifest().rootfs.image_config_path.exists());
        assert!(runnable.manifest().vm_state.path.exists());
    }

    #[tokio::test]
    async fn publish_advertises_snapshot_artifacts_to_p2p_after_commit() {
        let tempdir = TempDir::new().expect("tempdir should exist");
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: tempdir.path().join("repository"),
            cache_root: Some(tempdir.path().join("runtime-cache")),
            runtime_cache_root: Some(tempdir.path().join("runtime-cache").join("runtime")),
        })
        .expect("posix backend");
        let (repository, runtime_resolver) = backend.into_parts();
        let p2p = Arc::new(MockTransport::default());
        let manager = SnapshotManager::from_parts(repository, runtime_resolver, Some(p2p.clone()));

        let workspace = TempDir::new().expect("tempdir should exist");
        let (rootfs_lower, _, manifest) =
            write_mock_built_artifacts(workspace.path()).expect("mock artifacts should write");
        let snapshot_id = SnapshotId::generate();
        let metadata = SnapshotPublishMetadata {
            id: snapshot_id.clone(),
            ..SnapshotPublishMetadata::mock()
        };

        manager
            .publish(metadata, manifest, None)
            .await
            .expect("publish should commit");

        let vm_state_key = fixed_artifact_key(&snapshot_id, SNAPSHOT_ARTIFACT_LAYOUT.vm_state);
        let manifest_key =
            fixed_artifact_key(&snapshot_id, SNAPSHOT_ARTIFACT_LAYOUT.firecracker_manifest);
        let rootfs_layer_digest = crate::digest::FileDigest::describe(&rootfs_lower)
            .await
            .expect("describe rootfs lower");
        let rootfs_layer_key = layer_key_from_digest(&rootfs_layer_digest.sha256);

        assert!(p2p
            .lookup(&vm_state_key)
            .await
            .expect("lookup vm state")
            .is_some());
        assert!(p2p
            .lookup(&manifest_key)
            .await
            .expect("lookup manifest")
            .is_some());
        assert!(p2p
            .lookup(&rootfs_layer_key)
            .await
            .expect("lookup rootfs layer")
            .is_some());
    }

    #[tokio::test]
    async fn posix_resolve_never_repairs_missing_files_from_peers() {
        let tempdir = TempDir::new().expect("tempdir should exist");
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: tempdir.path().join("repository"),
            cache_root: Some(tempdir.path().join("runtime-cache")),
            runtime_cache_root: Some(tempdir.path().join("runtime-cache").join("runtime")),
        })
        .expect("posix backend");
        let repository = backend.repository();
        let p2p = Arc::new(MockTransport::default());
        let manager = SnapshotManager::from_parts(
            Arc::clone(&repository),
            backend.runtime_resolver(),
            Some(p2p.clone()),
        );
        let workspace = TempDir::new().expect("tempdir should exist");
        let (_, _, manifest) =
            write_mock_built_artifacts(workspace.path()).expect("mock artifacts should write");
        let snapshot_id = SnapshotId::generate();
        let metadata = SnapshotPublishMetadata {
            id: snapshot_id.clone(),
            ..SnapshotPublishMetadata::mock()
        };
        let record = manager
            .publish(metadata, manifest, None)
            .await
            .expect("publish should commit");
        let crate::repository::BlobLocation::Local(vm_state) = repository
            .locate_blob(&crate::repository::BlobKey::Snapshot(
                snapshot_id.clone(),
                crate::repository::SnapshotFile::VmState,
            ))
            .expect("posix locates snapshot files")
        else {
            panic!("posix reads snapshot files in place");
        };
        std::fs::remove_file(&vm_state).expect("remove vm state");

        // Peers still have the file, even given to the resolver directly.
        let resolver = crate::snapshot::resolver::RepositoryRuntimeResolver::new(
            repository,
            crate::snapshot::artifact_cache::LocalArtifactCache::new(
                tempdir.path().join("other-cache"),
                None,
            )
            .expect("local cache"),
            tempdir.path().join("other-runtime"),
            crate::image::cache::local_image_services_from_global_config().overlaybd_layers,
            Some(p2p),
        );
        let error = resolver
            .resolve(Arc::new(record))
            .await
            .expect_err("missing vm state must not be fetched from peers");
        assert!(matches!(
            error,
            crate::repository::RepositoryError::ArtifactNotFound { .. }
        ));
    }

    #[tokio::test]
    async fn failed_repository_commit_does_not_publish_to_p2p() {
        let p2p = Arc::new(MockTransport::default());
        let manager = SnapshotManager::from_parts(
            Arc::new(crate::snapshot::mock::MockRepository),
            Arc::new(crate::snapshot::mock::MockSnapshotRuntimeResolver),
            Some(p2p.clone()),
        );
        let workspace = TempDir::new().expect("tempdir");
        let (_, _, manifest) = write_mock_built_artifacts(workspace.path()).expect("artifacts");
        manager
            .publish(SnapshotPublishMetadata::mock(), manifest, None)
            .await
            .expect_err("repository rejects publication");
        assert_eq!(
            p2p.publish_count.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn failed_p2p_publication_does_not_undo_repository_commit() {
        let workspace = TempDir::new().expect("tempdir");
        let mut manager = test_manager(workspace.path());
        let p2p = Arc::new(MockTransport::default());
        p2p.fail_publish
            .store(true, std::sync::atomic::Ordering::Relaxed);
        manager.p2p_transport = Some(p2p.clone());
        let (_, _, manifest) =
            write_mock_built_artifacts(&workspace.path().join("artifacts")).expect("artifacts");
        let stored = manager
            .publish(SnapshotPublishMetadata::mock(), manifest, None)
            .await
            .expect("P2P failure must not fail the commit");
        assert!(p2p.publish_count.load(std::sync::atomic::Ordering::Relaxed) > 0);
        let loaded = manager.get(stored.id.to_string()).await.unwrap().unwrap();
        assert_eq!(loaded.id, stored.id);
        assert!(loaded.committed.is_some());
    }
}
