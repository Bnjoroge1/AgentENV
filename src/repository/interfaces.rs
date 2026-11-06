use std::path::{Path, PathBuf};

use async_trait::async_trait;
use tempfile::NamedTempFile;

use super::errors::{RepositoryError, RepositoryResult};
use super::{BlobKey, DocumentCollection, DocumentKey};
use crate::cfg::{SnapshotImageStoragePolicy, SnapshotPublishCompressionConfig};
use crate::types::SnapshotId;

/// How snapshots and volumes are published into one repository.
#[derive(Clone, Debug)]
pub struct PublishPolicy {
    /// Recontainerizes raw local layers as zfile before they are stored.
    pub compression: SnapshotPublishCompressionConfig,
    /// Whether disk images go to their source registry or to managed layers.
    pub image_storage: SnapshotImageStoragePolicy,
}

impl Default for PublishPolicy {
    /// Raw layers, stored as managed layers.
    fn default() -> Self {
        Self {
            compression: SnapshotPublishCompressionConfig {
                enabled: false,
                ..SnapshotPublishCompressionConfig::default()
            },
            image_storage: SnapshotImageStoragePolicy::default(),
        }
    }
}

/// What a stored layer is used for. It labels metrics and logs only; layers
/// are stored by digest alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerRole {
    Rootfs,
    AttachedDrive,
    Memory,
}

/// The contents [`Repository::put_blob`] stores.
#[derive(Debug)]
pub enum BlobBody<'a> {
    File(&'a Path),
    Bytes(Vec<u8>),
}

/// Where a stored blob is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobLocation {
    /// A path on this node.
    Local(PathBuf),
    /// The blob's URL.
    Remote(String),
}

/// What an update does to a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentChange {
    Keep,
    Put(Vec<u8>),
    Delete,
}

/// Decides how to change a document from its current bytes, if any. Backends
/// may call it again when a concurrent writer wins, so it must be a pure
/// function of its input.
pub type DocumentUpdate =
    Box<dyn Fn(Option<&[u8]>) -> RepositoryResult<DocumentChange> + Send + Sync>;

/// One version of a document read from the read-only mirror endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MirroredDocument {
    /// Parsed object payload.
    pub data: bytes::Bytes,
    /// Store-assigned version identifier. `None` when the backend does not
    /// expose object versions; only the current version is ever returned then.
    pub version_id: Option<String>,
    /// True when this is the current (latest) version of the object.
    pub is_current: bool,
    /// Last-modified time of this object version in unix milliseconds.
    pub last_modified_unix_ms: i64,
}

/// Primary-side availability for `GET /storage/health`.
///
/// `Degraded` means primary reads still succeed but a recent write failed with
/// an availability error: durable publication is impaired without the endpoint
/// being unreachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageHealthStatus {
    Up,
    Degraded,
    Down,
}

/// Point-in-time health of the repository's object storage.
///
/// `pending_publishes` is filled in by the API layer (it counts pending records
/// under the volumes root); repositories leave it at `0`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageHealthReport {
    /// `None` when the backend has no remote object store (e.g. posixfs).
    pub primary: Option<StorageHealthStatus>,
    pub fallback_configured: bool,
    /// Unix milliseconds until which the read breaker bypasses the primary.
    /// `None` when the breaker is closed.
    pub breaker_open_until_ms: Option<u64>,
    /// Most recent primary failure.
    pub last_error: Option<String>,
    pub pending_publishes: u64,
}

fn unsupported<T>(feature: &str) -> RepositoryResult<T> {
    Err(RepositoryError::Unsupported {
        feature: feature.to_owned(),
    })
}

#[async_trait]
/// Durable storage shared by every node: small shared documents, snapshot
/// files and layers, and volume backing layers.
///
/// A repository stores; it does not decide. The catalogs built on its
/// documents (the snapshot and volume catalogs, and
/// [`super::BuildCacheStore`]) own the records, aliases, and their rules, the
/// same on every backend. It depends on no module that builds on it.
///
/// The repository boundary excludes node-local derived state: runtime-ready
/// `image.json` files are materialized by the snapshot runtime resolver over
/// every backend, and node-local cache directories never leak into durable
/// records. Shared
/// layer imports must use atomic protocols so concurrent writers never expose
/// half-written layers.
pub trait Repository: Send + Sync {
    /// How snapshots and volumes are published into this repository.
    fn publish_policy(&self) -> PublishPolicy {
        PublishPolicy::default()
    }

    /// The overlaybd `repoBlobUrl` that reads layers stored here, if remote
    /// readers address them by URL.
    fn managed_layers_repo_blob_url(&self) -> Option<String> {
        None
    }

    /// Stores one blob. A layer that is already stored is kept, since its
    /// digest names its contents; a snapshot file is replaced.
    async fn put_blob(&self, _key: &BlobKey, _body: BlobBody<'_>) -> RepositoryResult<()> {
        unsupported("blob storage")
    }

    /// Where readers on this node find a blob: in place on a shared filesystem,
    /// or by URL.
    fn locate_blob(&self, _key: &BlobKey) -> RepositoryResult<BlobLocation> {
        unsupported("blob storage")
    }

    /// Whether a blob is stored.
    async fn has_blob(&self, _key: &BlobKey) -> RepositoryResult<bool> {
        unsupported("blob storage")
    }

    /// Downloads one blob to `destination`, returning its size.
    async fn fetch_blob(&self, _key: &BlobKey, _destination: &Path) -> RepositoryResult<u64> {
        unsupported("blob storage")
    }

    /// Reads one small blob; `ArtifactNotFound` when it is absent.
    async fn read_blob(&self, _key: &BlobKey) -> RepositoryResult<Vec<u8>> {
        unsupported("blob storage")
    }

    /// Removes every file of one snapshot. Shared layers stay. Missing files
    /// are considered success.
    async fn delete_snapshot_blobs(&self, _id: &SnapshotId) -> RepositoryResult<()> {
        unsupported("blob storage")
    }

    /// A new temporary file to prepare a blob in. It is placed where putting
    /// it costs least: a POSIX repository links it in without copying.
    fn staging_file(&self) -> RepositoryResult<NamedTempFile> {
        NamedTempFile::new().map_err(|error| RepositoryError::backend("create staging file", error))
    }

    /// Reads one shared document; `None` when absent.
    async fn get_document(&self, _key: DocumentKey) -> RepositoryResult<Option<Vec<u8>>> {
        unsupported("repository documents")
    }

    /// Atomically replaces one shared document.
    async fn put_document(&self, _key: DocumentKey, _bytes: Vec<u8>) -> RepositoryResult<()> {
        unsupported("repository documents")
    }

    /// Atomically applies `update` against concurrent writers on every node,
    /// returning the document it was applied to.
    async fn update_document(
        &self,
        _key: DocumentKey,
        _update: DocumentUpdate,
    ) -> RepositoryResult<Option<Vec<u8>>> {
        unsupported("repository documents")
    }

    /// Removes one shared document. Missing documents are considered success.
    async fn delete_document(&self, _key: DocumentKey) -> RepositoryResult<()> {
        unsupported("repository documents")
    }

    /// Lists up to `limit` document IDs after `after`, in the backend's stable order.
    async fn list_documents(
        &self,
        _collection: DocumentCollection,
        _after: Option<&str>,
        _limit: usize,
    ) -> RepositoryResult<Vec<String>> {
        unsupported("repository documents")
    }

    /// Reads every live document in `collection`, in the backend's stable ID order.
    async fn read_documents(
        &self,
        _collection: DocumentCollection,
    ) -> RepositoryResult<Vec<(String, Vec<u8>)>> {
        unsupported("repository documents")
    }

    /// Whether the repository's primary store is currently unreachable and a
    /// read fallback is serving traffic. This is the single outage signal for
    /// volume operations; backends without failover always return `false`.
    fn primary_unavailable(&self) -> bool {
        false
    }

    /// Health of the repository's durable object store.
    ///
    /// Backends without a remote object store return the default report
    /// (`primary: None`). `pending_publishes` is always `0` here; the API layer
    /// fills it from host-local pending records.
    fn storage_health(&self) -> StorageHealthReport {
        StorageHealthReport::default()
    }

    /// Lists versions of one shared document on the read-only mirror, newest
    /// first. Backends without a mirror return `Unsupported`.
    async fn mirrored_document_versions(
        &self,
        _key: DocumentKey,
    ) -> RepositoryResult<Vec<MirroredDocument>> {
        unsupported("repository mirror reads")
    }

    /// Whether the primary store holds `key`. Never consults the mirror; used
    /// by deferred publication to decide which bytes still need an upload.
    async fn has_blob_on_primary(&self, key: &BlobKey) -> RepositoryResult<bool> {
        self.has_blob(key).await
    }

    /// Uploads the local file `path` as the managed layer `digest`. Deferred
    /// publication decides separately whether the bytes are missing, so this
    /// writes to the primary unconditionally.
    async fn upload_managed_layer(&self, digest: &str, path: &Path) -> RepositoryResult<()> {
        self.put_blob(
            &BlobKey::Layer {
                digest: digest.to_owned(),
                role: LayerRole::Rootfs,
            },
            BlobBody::File(path),
        )
        .await
    }

    /// Lists every managed layer stored, as `(digest, size in bytes)`.
    ///
    /// Garbage collection correlates these objects with the digests reachable
    /// from live records; layers on a backend that cannot enumerate them are
    /// never collected.
    async fn list_managed_layers(&self) -> RepositoryResult<Vec<(String, u64)>> {
        unsupported("managed layer listing")
    }

    /// Deletes one managed layer by digest. Missing layers are success.
    async fn delete_managed_layer(&self, _digest: &str) -> RepositoryResult<()> {
        unsupported("managed layer deletion")
    }
}
