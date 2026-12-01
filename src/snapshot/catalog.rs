//! The shared snapshot catalog: one record per snapshot plus an alias binding,
//! stored as repository documents so every backend follows the same rules.
//!
//! Records are written before their aliases claim them and outlive them on
//! delete, so an alias whose record is missing or being deleted is stale and
//! can be claimed again.

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tracing::warn;

use super::publish;
use super::publish::SnapshotPublication;
use super::{
    CommittedSnapshot, MemoryStartupPackInfo, SnapshotAlias, SnapshotId, SnapshotPublicationStatus,
    SnapshotPublishMetadata, SnapshotPublishSource, SnapshotRecord, SnapshotSource,
    SnapshotSourceKind, TemplateBuildErrorReason, TemplateBuildInfo, TemplateBuildStatus,
};
use crate::repository::{
    DocumentChange, DocumentCollection, DocumentKey, Repository, RepositoryError, RepositoryResult,
};
use crate::snapshot::SandboxSnapshotManifest;

const MAX_ALIAS_CLAIM_ATTEMPTS: usize = 5;

/// Snapshot record list filter.
///
/// When multiple fields are present they combine with AND semantics.
/// When all fields are `None`, the filter matches all snapshot records,
/// including pending template builds and committed snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotListFilter {
    /// Match aliases that start with this prefix.
    pub alias_prefix: Option<String>,
    /// Restrict results to this exact set of snapshot ids.
    pub snapshot_ids: Option<Vec<SnapshotId>>,
    /// Restrict results to a single snapshot id or exact alias.
    pub snapshot_id_or_alias: Option<String>,
    /// Restrict results to snapshots captured from this source sandbox id.
    ///
    /// This only matches records whose source is [`SnapshotSourceKind::Sandbox`].
    pub source_sandbox_id: Option<String>,
    /// Restrict results to records with these source kinds.
    pub sources: Option<Vec<SnapshotSourceKind>>,
    /// Restrict results to template records whose build status is in this set.
    ///
    /// Sandbox records never match this field.
    pub template_statuses: Option<Vec<TemplateBuildStatus>>,
    /// Hides template records that a rebuild superseded. Readers that must see
    /// every snapshot, such as garbage collection and sandboxes, leave it unset.
    pub hide_superseded: bool,
}

impl SnapshotListFilter {
    pub fn matches_all() -> Self {
        Self::default()
    }

    pub fn by_ids<I>(snapshot_ids: I) -> Self
    where
        I: IntoIterator<Item = SnapshotId>,
    {
        Self {
            snapshot_ids: Some(snapshot_ids.into_iter().collect()),
            ..Self::default()
        }
    }

    pub fn templates() -> Self {
        Self {
            sources: Some(vec![SnapshotSourceKind::Template]),
            ..Self::default()
        }
    }

    pub fn sandbox_snapshots(
        source_sandbox_id: Option<String>,
        snapshot_id_or_alias: Option<String>,
    ) -> Self {
        Self {
            sources: Some(vec![SnapshotSourceKind::Sandbox]),
            source_sandbox_id,
            snapshot_id_or_alias: snapshot_id_or_alias.map(|value| {
                let unqualified = value
                    .rsplit_once('/')
                    .map_or(value.as_str(), |(_, name)| name);
                unqualified
                    .split_once(':')
                    .map_or(unqualified, |(name, _)| name)
                    .to_string()
            }),
            ..Self::default()
        }
    }
}

/// Snapshot records and alias bindings shared by every node.
#[async_trait]
pub trait SnapshotCatalog {
    /// Stores a captured snapshot and commits its record.
    async fn publish(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
    ) -> RepositoryResult<SnapshotRecord>;

    /// Like [`Self::publish`], retaining any transformed local layer files
    /// until the caller finishes best-effort P2P publication after the commit.
    async fn publish_with_local_layers(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
    ) -> RepositoryResult<SnapshotPublication>;

    /// Loads one snapshot record by ID or alias.
    async fn get(&self, id_or_alias: &str) -> RepositoryResult<Option<SnapshotRecord>>;

    /// Lists snapshot records matching `filter`, newest first.
    async fn list(&self, filter: SnapshotListFilter) -> RepositoryResult<Vec<SnapshotRecord>>;

    /// Deletes one snapshot by ID or alias, with its alias binding, build log,
    /// and per-snapshot files. Missing snapshots are considered success.
    async fn delete(&self, id_or_alias: &str) -> RepositoryResult<()>;

    /// Resolves an alias to the snapshot that currently owns it.
    async fn resolve_alias(&self, alias: &str) -> RepositoryResult<Option<SnapshotId>>;

    /// Atomically transitions one template build from waiting to building.
    async fn try_start_build(&self, id: &SnapshotId) -> RepositoryResult<SnapshotRecord>;

    /// Marks one template build as failed.
    async fn mark_build_error(
        &self,
        id: &SnapshotId,
        reason: TemplateBuildErrorReason,
    ) -> RepositoryResult<()>;
    /// Marks one sandbox-capture publication as failed. A no-op when the
    /// record is already committed, being deleted, or gone.
    async fn mark_publication_error(&self, id: &SnapshotId, error: String) -> RepositoryResult<()>;

    /// Writes a record that is not finished yet: a waiting template build, or
    /// a sandbox capture whose layers are still uploading (`publication`
    /// status `Publishing`). A waiting template build reserves its alias in
    /// the same step, so the name cannot be taken by another writer while it
    /// builds. A publishing sandbox capture does **not**: the name is bound by
    /// the commit, so no reader can resolve an alias to a snapshot whose
    /// layers are still uploading, and a failed publication cannot keep the
    /// name against a later capture. Rejects a record that is already
    /// committed or is neither shape.
    async fn create(&self, record: SnapshotRecord) -> RepositoryResult<SnapshotRecord>;

    /// Moves template `alias` from the build `old` to its replacement `new`,
    /// then marks `old` as superseded by `new`. Fails when the name no longer
    /// belongs to `old` or `new` is not a finished build, and then changes
    /// nothing.
    async fn replace_template_alias(
        &self,
        alias: &SnapshotAlias,
        old: &SnapshotId,
        new: &SnapshotId,
    ) -> RepositoryResult<()>;
}

#[async_trait]
impl<R: Repository + ?Sized> SnapshotCatalog for R {
    async fn create(&self, record: SnapshotRecord) -> RepositoryResult<SnapshotRecord> {
        let pre_created = match &record.source {
            SnapshotSource::Template { build } => build.status == TemplateBuildStatus::Waiting,
            SnapshotSource::Sandbox { .. } => {
                record.publication.as_ref().is_some_and(|publication| {
                    publication.status == SnapshotPublicationStatus::Publishing
                })
            }
        };
        if !pre_created {
            return Err(RepositoryError::InvalidRequest {
                reason:
                    "only waiting template builds and publishing sandbox snapshots can be pre-created"
                        .to_string(),
            });
        }
        if record.committed.is_some() {
            return Err(RepositoryError::InvalidRequest {
                reason: "pre-created snapshot records must not already be committed".to_string(),
            });
        }
        if let Some(alias) = record.alias.as_ref() {
            ensure_alias_available(self, alias, &record.id).await?;
        }
        let bytes = encode_record(&record)?;
        let existing = self
            .update_document(
                DocumentKey::SnapshotRecord(record.id.clone()),
                Box::new(move |current| {
                    Ok(match current {
                        None => DocumentChange::Put(bytes.clone()),
                        Some(_) => DocumentChange::Keep,
                    })
                }),
            )
            .await?;
        if existing.is_some() {
            return Err(RepositoryError::InvalidRequest {
                reason: format!("snapshot '{}' already exists", record.id),
            });
        }
        // Only a waiting template build reserves its name now. A sandbox
        // capture binds its alias in `commit`, so an alias never resolves to
        // a record that has no committed artifacts to run.
        if let (SnapshotSource::Template { .. }, Some(alias)) =
            (&record.source, record.alias.as_ref())
        {
            if let Err(error) = claim_alias(self, alias, &record.id).await {
                if let Err(rollback) = self
                    .delete_document(DocumentKey::SnapshotRecord(record.id.clone()))
                    .await
                {
                    warn!(snapshot_id = %record.id, error = %rollback, "failed to roll back snapshot record");
                }
                return Err(error);
            }
        }
        Ok(record)
    }

    async fn replace_template_alias(
        &self,
        alias: &SnapshotAlias,
        old: &SnapshotId,
        new: &SnapshotId,
    ) -> RepositoryResult<()> {
        swap_template_alias(self, alias, old, new).await
    }

    async fn publish(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
    ) -> RepositoryResult<SnapshotRecord> {
        Ok(self
            .publish_with_local_layers(metadata, manifest)
            .await?
            .record)
    }

    async fn publish_with_local_layers(
        &self,
        metadata: SnapshotPublishMetadata,
        manifest: SandboxSnapshotManifest,
    ) -> RepositoryResult<SnapshotPublication> {
        publish::publish(self, metadata, manifest).await
    }

    /// Snapshots being deleted are hidden, since their files may be gone.
    async fn get(&self, id_or_alias: &str) -> RepositoryResult<Option<SnapshotRecord>> {
        Ok(find_record(self, id_or_alias)
            .await?
            .filter(|record| !record.deleting))
    }

    async fn list(&self, filter: SnapshotListFilter) -> RepositoryResult<Vec<SnapshotRecord>> {
        let mut records = Vec::new();
        for (id, bytes) in self
            .read_documents(DocumentCollection::SnapshotRecords)
            .await?
        {
            let record = decode_record(&id, &bytes)?;
            if !record.deleting && matches_filter(&record, &filter) {
                records.push(record);
            }
        }
        records.sort_by(|left, right| {
            right
                .created_at_unix_ms
                .cmp(&left.created_at_unix_ms)
                .then_with(|| left.id.to_string().cmp(&right.id.to_string()))
        });
        Ok(records)
    }

    async fn delete(&self, id_or_alias: &str) -> RepositoryResult<()> {
        // A delete that failed partway leaves the record marked; retrying by
        // ID finishes it.
        let Some(record) = find_record(self, id_or_alias).await? else {
            if let Ok(id) = SnapshotId::parse(id_or_alias) {
                self.delete_document(DocumentKey::BuildLog(id)).await?;
            }
            return Ok(());
        };
        let id = record.id;
        // A startup manifest stored from now on is removed rather than
        // attached, even if it lands after the files are deleted, and the
        // snapshot can no longer be committed. Cleanup uses the record as
        // marked, which includes any commit that landed before.
        let (marked, _) = update_record(self, &id, |_, record| {
            Ok(match record {
                Some(mut record) if !record.deleting => {
                    record.deleting = true;
                    (Some(record.clone()), Some(record))
                }
                record => (None, record),
            })
        })
        .await?;
        let Some(record) = marked else {
            // Another delete finished first.
            return Ok(());
        };
        // The name is free once the delete starts, so a delete that stops
        // partway does not keep it.
        if let Some(alias) = record.alias {
            release_alias(self, alias, &id).await?;
        }
        let publications = record
            .committed
            .map(|committed| committed.disk_publications)
            .unwrap_or_default();
        // Files go before the record, so a failed delete can be retried.
        super::store::delete_snapshot(self, &id, &publications).await?;
        self.delete_document(DocumentKey::BuildLog(id.clone()))
            .await?;
        self.delete_document(DocumentKey::SnapshotRecord(id)).await
    }

    async fn resolve_alias(&self, alias: &str) -> RepositoryResult<Option<SnapshotId>> {
        let alias = parse_alias(alias)?;
        Ok(alias_owner(self, &alias)
            .await?
            .and_then(|(id, record)| (!record.deleting).then_some(id)))
    }

    async fn try_start_build(&self, id: &SnapshotId) -> RepositoryResult<SnapshotRecord> {
        let now = now_unix_ms();
        update_record(self, id, move |id, record| {
            let mut record = record.filter(|record| !record.deleting).ok_or_else(|| {
                RepositoryError::SnapshotNotFound {
                    lookup: id.to_string(),
                }
            })?;
            let build = template_build(&mut record)?;
            if build.status != TemplateBuildStatus::Waiting {
                return Err(RepositoryError::InvalidRequest {
                    reason: format!("template build '{id}' is not in waiting state"),
                });
            }
            build.status = TemplateBuildStatus::Building;
            build.started_at_unix_ms = Some(now);
            build.error_reason = None;
            record.updated_at_unix_ms = now;
            Ok((Some(record.clone()), record))
        })
        .await
        .map(|(record, written)| written.unwrap_or(record))
    }

    async fn mark_build_error(
        &self,
        id: &SnapshotId,
        reason: TemplateBuildErrorReason,
    ) -> RepositoryResult<()> {
        let now = now_unix_ms();
        update_record(self, id, move |id, record| {
            let mut record = record.filter(|record| !record.deleting).ok_or_else(|| {
                RepositoryError::SnapshotNotFound {
                    lookup: id.to_string(),
                }
            })?;
            let build = template_build(&mut record)?;
            build.status = TemplateBuildStatus::Error;
            build.finished_at_unix_ms = Some(now);
            build.error_reason = Some(reason.clone());
            record.updated_at_unix_ms = now;
            Ok((Some(record), ()))
        })
        .await
        .map(|((), _)| ())
    }

    /// Marks one sandbox-capture publication as failed. Committed, deleted,
    /// and absent records are left untouched, so a late failure report after
    /// the record moved on is a no-op.
    async fn mark_publication_error(&self, id: &SnapshotId, error: String) -> RepositoryResult<()> {
        let now = now_unix_ms();
        update_record(self, id, move |_, record| {
            let Some(mut record) = record else {
                return Ok((None, ()));
            };
            if record.deleting {
                return Ok((None, ()));
            }
            let Some(publication) = record.publication.as_mut() else {
                return Ok((None, ()));
            };
            if record.committed.is_some()
                || publication.status != SnapshotPublicationStatus::Publishing
            {
                return Ok((None, ()));
            }
            publication.status = SnapshotPublicationStatus::Failed;
            publication.finished_at_unix_ms = Some(now);
            publication.error = Some(error.clone());
            record.updated_at_unix_ms = now;
            Ok((Some(record), ()))
        })
        .await
        .map(|((), _)| ())
    }
}

/// Commits a stored snapshot's record and then claims its alias. A committed
/// record cannot be committed again.
pub(crate) async fn commit<R>(
    repository: &R,
    metadata: &SnapshotPublishMetadata,
    committed: CommittedSnapshot,
) -> RepositoryResult<SnapshotRecord>
where
    R: Repository + ?Sized,
{
    let id = metadata.id.clone();
    let now = now_unix_ms();
    let next = {
        let metadata = metadata.clone();
        move |current: Option<SnapshotRecord>| -> RepositoryResult<SnapshotRecord> {
            let Some(mut record) = current else {
                // Sandbox captures always pre-create their pending record
                // (`SnapshotManager::begin_publication`, status `Publishing`)
                // before this detached commit runs. A missing record here
                // means `SnapshotCatalog::delete` removed it, files and all,
                // while the upload was still in flight: creating a fresh
                // record would resurrect a deleted snapshot that can
                // reference files delete already removed. Template builds
                // and other synchronous callers never pre-create a record,
                // so `None` is their normal, expected first commit.
                if matches!(metadata.source, SnapshotPublishSource::Sandbox { .. }) {
                    return Err(RepositoryError::SnapshotNotFound {
                        lookup: metadata.id.to_string(),
                    });
                }
                return Ok(new_committed_record(&metadata, committed.clone(), now));
            };
            if record.committed.is_some() {
                return Err(RepositoryError::InvalidRequest {
                    reason: format!("snapshot '{}' is already committed", record.id),
                });
            }
            if record.deleting {
                return Err(RepositoryError::InvalidRequest {
                    reason: format!("snapshot '{}' is being deleted", record.id),
                });
            }
            record.mark_committed(
                metadata.alias.clone(),
                metadata.resources,
                committed.clone(),
                metadata.source.clone(),
                now,
            );
            Ok(record)
        }
    };
    let (previous, written) = update_record(repository, &id, move |_, record| {
        let next = next(record.clone())?;
        Ok((Some(next.clone()), (record, next)))
    })
    .await?;
    let (previous, _next) = previous;
    // `written` is the record the update actually stored, including its
    // revision bump; `_next` is the pre-write decision for the same fields.
    let record = written.unwrap_or(_next);
    let Some(alias) = metadata.alias.as_ref() else {
        return Ok(record);
    };
    if let Err(error) = claim_alias(repository, alias, &id).await {
        // Restore the record this commit replaced, unless it changed since.
        let written_bytes = encode_record(&record)?;
        let restored = match previous.as_ref() {
            Some(previous) => DocumentChange::Put(encode_record(previous)?),
            None => DocumentChange::Delete,
        };
        let rolled_back = repository
            .update_document(
                DocumentKey::SnapshotRecord(id.clone()),
                Box::new(move |current| {
                    Ok(if current == Some(written_bytes.as_slice()) {
                        restored.clone()
                    } else {
                        DocumentChange::Keep
                    })
                }),
            )
            .await;
        if let Err(rollback) = rolled_back {
            warn!(snapshot_id = %id, error = %rollback, "failed to roll back snapshot record");
        }
        return Err(error);
    }
    Ok(record)
}

/// Fails with the alias owner when a live snapshot other than `id` owns `alias`.
pub(crate) async fn ensure_alias_available<R>(
    repository: &R,
    alias: &SnapshotAlias,
    id: &SnapshotId,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    match alias_owner(repository, alias).await? {
        Some((existing, record)) if &existing != id && !record.deleting => {
            Err(alias_conflict(alias, existing, id))
        }
        _ => Ok(()),
    }
}

/// Records a stored startup manifest on a committed snapshot. Returns false
/// when the snapshot is gone or being deleted, so the caller can remove its
/// files.
pub(crate) async fn attach_startup_manifest<R>(
    repository: &R,
    id: &SnapshotId,
    info: MemoryStartupPackInfo,
) -> RepositoryResult<bool>
where
    R: Repository + ?Sized,
{
    let now = now_unix_ms();
    update_record(repository, id, move |_, record| {
        let Some(mut record) = record.filter(|record| !record.deleting) else {
            return Ok((None, false));
        };
        let Some(committed) = record.committed.as_mut() else {
            return Err(RepositoryError::InvalidRequest {
                reason: format!("snapshot '{}' is not committed", record.id),
            });
        };
        if committed.memory_startup.is_some() {
            return Ok((None, true));
        }
        committed.memory_startup = Some(info.clone());
        record.updated_at_unix_ms = now;
        Ok((Some(record), true))
    })
    .await
    .map(|(attached, _)| attached)
}

fn new_committed_record(
    metadata: &SnapshotPublishMetadata,
    committed: CommittedSnapshot,
    now: i64,
) -> SnapshotRecord {
    let source = match metadata.source.clone() {
        SnapshotPublishSource::Template => SnapshotSource::Template {
            build: TemplateBuildInfo {
                status: TemplateBuildStatus::Ready,
                started_at_unix_ms: None,
                finished_at_unix_ms: Some(now),
                error_reason: None,
            },
        },
        SnapshotPublishSource::Sandbox {
            source_sandbox_id,
            source_sandbox_metadata,
        } => SnapshotSource::Sandbox {
            source_sandbox_id,
            source_sandbox_metadata,
        },
    };
    SnapshotRecord {
        id: metadata.id.clone(),
        alias: metadata.alias.clone(),
        source,
        resources: metadata.resources,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
        revision: 0,
        committed: Some(committed),
        publication: None,
        deleting: false,
        superseded_by: None,
    }
}

fn template_build(record: &mut SnapshotRecord) -> RepositoryResult<&mut TemplateBuildInfo> {
    match &mut record.source {
        SnapshotSource::Template { build } => Ok(build),
        SnapshotSource::Sandbox { .. } => Err(RepositoryError::InvalidRequest {
            reason: format!("snapshot '{}' is not a template build", record.id),
        }),
    }
}

/// Atomically applies `decide` to one snapshot record and writes the record it
/// returns, if any. `decide` must be pure: it runs again on the state the
/// update was applied to, to report the outcome.
///
/// Every written record has its `revision` bumped relative to the record it
/// replaced, so readers can tell any two writes apart even when they share a
/// millisecond timestamp. Returns the outcome plus the record actually
/// written (post-bump), so callers that need byte-identity with the stored
/// document do not have to reconstruct it.
async fn update_record<R, T>(
    repository: &R,
    id: &SnapshotId,
    decide: impl Fn(&SnapshotId, Option<SnapshotRecord>) -> RepositoryResult<(Option<SnapshotRecord>, T)>
        + Clone
        + Send
        + Sync
        + 'static,
) -> RepositoryResult<(T, Option<SnapshotRecord>)>
where
    R: Repository + ?Sized,
{
    let update = decide.clone();
    let update_id = id.clone();
    let written = std::sync::Arc::new(std::sync::Mutex::new(None));
    let closure_written = std::sync::Arc::clone(&written);
    let applied_to = repository
        .update_document(
            DocumentKey::SnapshotRecord(id.clone()),
            Box::new(move |bytes| {
                let record = bytes
                    .map(|bytes| decode_record(&update_id.to_string(), bytes))
                    .transpose()?;
                Ok(match update(&update_id, record.clone())?.0 {
                    Some(mut next) => {
                        next.revision = record.map_or(0, |record| record.revision) + 1;
                        *closure_written.lock().expect("written record mutex") = Some(next.clone());
                        DocumentChange::Put(encode_record(&next)?)
                    }
                    None => DocumentChange::Keep,
                })
            }),
        )
        .await?;
    let record = applied_to
        .map(|bytes| decode_record(&id.to_string(), &bytes))
        .transpose()?;
    let written = written.lock().expect("written record mutex").clone();
    Ok((decide(id, record)?.1, written))
}

/// Points `alias` at `id` unless a live snapshot already owns it.
async fn claim_alias<R>(
    repository: &R,
    alias: &SnapshotAlias,
    id: &SnapshotId,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let key = DocumentKey::SnapshotAlias(alias.clone());
    let claimed = encode_alias(id)?;
    for _ in 0..MAX_ALIAS_CLAIM_ATTEMPTS {
        let current = repository.get_document(key.clone()).await?;
        if let Some(bytes) = current.as_deref() {
            let existing = decode_alias(alias, bytes)?;
            if &existing == id {
                return Ok(());
            }
            if read_record(repository, &existing)
                .await?
                .is_some_and(|record| !record.deleting)
            {
                return Err(alias_conflict(alias, existing, id));
            }
        }
        let (expected, claimed) = (current.clone(), claimed.clone());
        let applied_to = repository
            .update_document(
                key.clone(),
                Box::new(move |now| {
                    Ok(if now == expected.as_deref() {
                        DocumentChange::Put(claimed.clone())
                    } else {
                        DocumentChange::Keep
                    })
                }),
            )
            .await?;
        if applied_to == current {
            return Ok(());
        }
    }
    Err(RepositoryError::Backend {
        message: format!("snapshot alias '{alias}' changed too often while claiming it"),
        source: None,
    })
}

/// Removes `alias` if it still points at `id`.
async fn release_alias<R>(
    repository: &R,
    alias: SnapshotAlias,
    id: &SnapshotId,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let owned = encode_alias(id)?;
    let target = id.clone();
    let alias_for_decode = alias.clone();
    repository
        .update_document(
            DocumentKey::SnapshotAlias(alias),
            Box::new(move |current| {
                let Some(bytes) = current else {
                    return Ok(DocumentChange::Keep);
                };
                // Accept any encoding of the same ID, such as a legacy one.
                Ok(
                    if bytes == owned.as_slice()
                        || decode_alias(&alias_for_decode, bytes)? == target
                    {
                        DocumentChange::Delete
                    } else {
                        DocumentChange::Keep
                    },
                )
            }),
        )
        .await?;
    Ok(())
}

/// Moves `alias` from the build `old` to its replacement `new`, then
/// supersedes `old`. The alias document is the commit point: once it names
/// `new`, the name resolves to the replacement. The replacement then takes the
/// name on its record, and `old` drops it. Both follow-up writes are
/// idempotent, so calling again with the same pair finishes an interrupted
/// swap. If the replacement cannot take the name, the alias goes back to `old`.
async fn swap_template_alias<R>(
    repository: &R,
    alias: &SnapshotAlias,
    old: &SnapshotId,
    new: &SnapshotId,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    if old == new {
        return Err(RepositoryError::InvalidRequest {
            reason: format!("template build '{new}' cannot supersede itself"),
        });
    }
    let replacement = read_record(repository, new).await?;
    if !replacement.is_some_and(|record| record.committed.is_some() && !record.deleting) {
        return Err(RepositoryError::InvalidRequest {
            reason: format!("replacement build '{new}' is not finished"),
        });
    }
    let owner = repository
        .get_document(DocumentKey::SnapshotAlias(alias.clone()))
        .await?;
    match owner
        .as_deref()
        .map(|bytes| decode_alias(alias, bytes))
        .transpose()?
    {
        // An earlier call already moved the name.
        Some(current) if &current == new => {}
        Some(current) if &current == old => {
            if !compare_and_swap_alias(repository, alias, old, new).await? {
                return Err(alias_moved(alias, old));
            }
        }
        Some(current) => return Err(alias_conflict(alias, current, new)),
        None => return Err(alias_moved(alias, old)),
    }
    if let Err(error) = set_record_alias(repository, new, alias).await {
        if let Err(rollback) = compare_and_swap_alias(repository, alias, new, old).await {
            warn!(alias = %alias, snapshot_id = %new, error = %rollback, "failed to return alias to the previous build");
        }
        return Err(error);
    }
    if let Err(error) = supersede_record(repository, alias, old, new).await {
        // The name already moved, so the swap stands. A retry marks `old`.
        warn!(alias = %alias, snapshot_id = %old, error = %error, "template name moved, but the previous build was not marked superseded");
    }
    Ok(())
}

fn alias_moved(alias: &SnapshotAlias, old: &SnapshotId) -> RepositoryError {
    RepositoryError::InvalidRequest {
        reason: format!("alias '{alias}' no longer names build '{old}'"),
    }
}

/// Points `alias` at `to` if it currently points at `from`. Returns whether it did.
async fn compare_and_swap_alias<R>(
    repository: &R,
    alias: &SnapshotAlias,
    from: &SnapshotId,
    to: &SnapshotId,
) -> RepositoryResult<bool>
where
    R: Repository + ?Sized,
{
    let expected = encode_alias(from)?;
    let expected_now = expected.clone();
    let claimed = encode_alias(to)?;
    let previous = repository
        .update_document(
            DocumentKey::SnapshotAlias(alias.clone()),
            Box::new(move |current| {
                Ok(if current == Some(expected.as_slice()) {
                    DocumentChange::Put(claimed.clone())
                } else {
                    DocumentChange::Keep
                })
            }),
        )
        .await?;
    Ok(previous.as_deref() == Some(expected_now.as_slice()))
}

/// Gives the replacement build the name on its own record.
async fn set_record_alias<R>(
    repository: &R,
    id: &SnapshotId,
    alias: &SnapshotAlias,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let now = now_unix_ms();
    let alias = alias.clone();
    update_record(repository, id, move |id, record| {
        let mut record = record.filter(|record| !record.deleting).ok_or_else(|| {
            RepositoryError::SnapshotNotFound {
                lookup: id.to_string(),
            }
        })?;
        if record.alias.as_ref() == Some(&alias) {
            return Ok((None, ()));
        }
        record.alias = Some(alias.clone());
        record.updated_at_unix_ms = now;
        Ok((Some(record), ()))
    })
    .await
    .map(|((), _)| ())
}

/// Marks `old` as superseded by `new`, dropping the name it handed to `new`.
async fn supersede_record<R>(
    repository: &R,
    alias: &SnapshotAlias,
    old: &SnapshotId,
    new: &SnapshotId,
) -> RepositoryResult<()>
where
    R: Repository + ?Sized,
{
    let now = now_unix_ms();
    let alias = alias.clone();
    let new = new.clone();
    update_record(repository, old, move |_, record| {
        let Some(mut record) = record.filter(|record| !record.deleting) else {
            return Ok((None, ()));
        };
        if record.superseded_by.as_ref() == Some(&new) {
            return Ok((None, ()));
        }
        record.superseded_by = Some(new.clone());
        if record.alias.as_ref() == Some(&alias) {
            record.alias = None;
        }
        record.updated_at_unix_ms = now;
        Ok((Some(record), ()))
    })
    .await
    .map(|((), _)| ())
}

/// The snapshot that owns `alias`, including one being deleted, removing the
/// alias when its snapshot is gone.
async fn alias_owner<R>(
    repository: &R,
    alias: &SnapshotAlias,
) -> RepositoryResult<Option<(SnapshotId, SnapshotRecord)>>
where
    R: Repository + ?Sized,
{
    let Some(bytes) = repository
        .get_document(DocumentKey::SnapshotAlias(alias.clone()))
        .await?
    else {
        return Ok(None);
    };
    let id = decode_alias(alias, &bytes)?;
    if let Some(record) = read_record(repository, &id).await? {
        return Ok(Some((id, record)));
    }
    warn!(alias = %alias, snapshot_id = %id, "cleaning up stale alias pointing to missing snapshot");
    release_alias(repository, alias.clone(), &id).await?;
    Ok(None)
}

/// Finds a snapshot by ID or alias, including one being deleted.
async fn find_record<R>(
    repository: &R,
    id_or_alias: &str,
) -> RepositoryResult<Option<SnapshotRecord>>
where
    R: Repository + ?Sized,
{
    if let Ok(id) = SnapshotId::parse(id_or_alias) {
        if let Some(record) = read_record(repository, &id).await? {
            return Ok(Some(record));
        }
    }
    let alias = parse_alias(id_or_alias)?;
    Ok(alias_owner(repository, &alias)
        .await?
        .map(|(_, record)| record))
}

async fn read_record<R>(repository: &R, id: &SnapshotId) -> RepositoryResult<Option<SnapshotRecord>>
where
    R: Repository + ?Sized,
{
    repository
        .get_document(DocumentKey::SnapshotRecord(id.clone()))
        .await?
        .map(|bytes| decode_record(&id.to_string(), &bytes))
        .transpose()
}

fn parse_alias(alias: &str) -> RepositoryResult<SnapshotAlias> {
    SnapshotAlias::parse(alias).map_err(|error| RepositoryError::InvalidRequest {
        reason: format!("invalid alias '{alias}': {error}"),
    })
}

fn alias_conflict(alias: &SnapshotAlias, existing: SnapshotId, id: &SnapshotId) -> RepositoryError {
    RepositoryError::AliasConflict {
        alias: alias.to_string(),
        existing,
        new_id: id.clone(),
    }
}

fn decode_record(id: &str, bytes: &[u8]) -> RepositoryResult<SnapshotRecord> {
    serde_json::from_slice(bytes)
        .map_err(|error| RepositoryError::backend(format!("parse snapshot record '{id}'"), error))
}

fn encode_record(record: &SnapshotRecord) -> RepositoryResult<Vec<u8>> {
    serde_json::to_vec_pretty(record)
        .map_err(|error| RepositoryError::backend("serialize snapshot record", error))
}

fn decode_alias(alias: &SnapshotAlias, bytes: &[u8]) -> RepositoryResult<SnapshotId> {
    serde_json::from_slice(bytes)
        .map_err(|error| RepositoryError::backend(format!("parse alias '{alias}'"), error))
}

fn encode_alias(id: &SnapshotId) -> RepositoryResult<Vec<u8>> {
    serde_json::to_vec(id).map_err(|error| RepositoryError::backend("serialize alias", error))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn matches_filter(record: &SnapshotRecord, filter: &SnapshotListFilter) -> bool {
    if let Some(alias_prefix) = filter.alias_prefix.as_deref() {
        match record.alias.as_ref() {
            Some(alias) if alias.to_string().starts_with(alias_prefix) => {}
            _ => return false,
        }
    }

    if let Some(ids) = filter.snapshot_ids.as_ref() {
        if !ids.iter().any(|id| id == &record.id) {
            return false;
        }
    }

    if let Some(id_or_alias) = filter.snapshot_id_or_alias.as_deref() {
        if record.id.to_string() != id_or_alias
            && record
                .alias
                .as_ref()
                .is_none_or(|alias| alias.as_ref() != id_or_alias)
        {
            return false;
        }
    }

    if let Some(source_sandbox_id) = filter.source_sandbox_id.as_deref() {
        match &record.source {
            SnapshotSource::Sandbox {
                source_sandbox_id: record_source_sandbox_id,
                ..
            } if record_source_sandbox_id == source_sandbox_id => {}
            _ => return false,
        }
    }

    if let Some(sources) = filter.sources.as_ref() {
        let source = match &record.source {
            SnapshotSource::Template { .. } => SnapshotSourceKind::Template,
            SnapshotSource::Sandbox { .. } => SnapshotSourceKind::Sandbox,
        };
        if !sources.contains(&source) {
            return false;
        }
    }

    if let Some(statuses) = filter.template_statuses.as_ref() {
        let SnapshotSource::Template { build } = &record.source else {
            return false;
        };
        if !statuses.contains(&build.status) {
            return false;
        };
    }

    if filter.hide_superseded && record.superseded_by.is_some() {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use tempfile::TempDir;

    use super::*;
    use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};

    fn repository(root: &Path) -> Arc<dyn Repository> {
        PosixFsBackend::new(PosixFsBackendConfig {
            root: root.join("repository"),
            cache_root: Some(root.join("cache")),
            runtime_cache_root: None,
        })
        .expect("posix backend")
        .repository()
    }

    fn metadata(alias: Option<&str>, source: SnapshotPublishSource) -> SnapshotPublishMetadata {
        SnapshotPublishMetadata {
            id: SnapshotId::generate(),
            alias: alias.map(|alias| SnapshotAlias::parse(alias).expect("alias")),
            source,
            ..SnapshotPublishMetadata::mock()
        }
    }

    async fn committed(
        repository: &dyn Repository,
        alias: Option<&str>,
        source: SnapshotPublishSource,
    ) -> RepositoryResult<SnapshotId> {
        let metadata = metadata(alias, source.clone());
        // Sandbox-sourced commits require a pre-created pending record (see
        // `SnapshotManager::begin_publication`); mirror that here instead of
        // calling `commit` straight from nothing.
        if matches!(source, SnapshotPublishSource::Sandbox { .. }) {
            repository
                .create(SnapshotRecord::sandbox_publishing(&metadata, None))
                .await?;
        }
        commit(repository, &metadata, CommittedSnapshot::mock()).await?;
        Ok(metadata.id)
    }

    async fn listed(repository: &dyn Repository, filter: SnapshotListFilter) -> Vec<SnapshotId> {
        repository
            .list(filter)
            .await
            .expect("list")
            .into_iter()
            .map(|record| record.id)
            .collect()
    }

    #[tokio::test]
    async fn list_applies_record_filters() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let template = SnapshotPublishSource::Template;
        let sandbox = |id: &str| SnapshotPublishSource::Sandbox {
            source_sandbox_id: id.to_owned(),
            source_sandbox_metadata: None,
        };
        let template_alpha = committed(repository, Some("template-alpha"), template.clone())
            .await
            .unwrap();
        let template_beta = committed(repository, Some("template-beta"), template.clone())
            .await
            .unwrap();
        let sandbox_one = committed(repository, Some("sandbox-one"), sandbox("sandbox-1"))
            .await
            .unwrap();
        let sandbox_two = committed(repository, Some("sandbox-two"), sandbox("sandbox-2"))
            .await
            .unwrap();
        let errored_template = SnapshotId::generate();
        repository
            .create(SnapshotRecord::template_waiting(
                errored_template.clone(),
                Some(SnapshotAlias::parse("template-error").unwrap()),
                Default::default(),
            ))
            .await
            .unwrap();
        repository
            .mark_build_error(&errored_template, TemplateBuildErrorReason::new("boom"))
            .await
            .unwrap();

        let ids = listed(
            repository,
            SnapshotListFilter::by_ids([template_alpha.clone(), sandbox_one.clone()]),
        )
        .await;
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&template_alpha) && ids.contains(&sandbox_one));

        let ids = listed(
            repository,
            SnapshotListFilter {
                alias_prefix: Some("template-".to_string()),
                ..SnapshotListFilter::default()
            },
        )
        .await;
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&template_beta) && ids.contains(&errored_template));

        let ids = listed(repository, SnapshotListFilter::templates()).await;
        assert_eq!(ids.len(), 3);
        assert!(!ids.contains(&sandbox_one));

        let ids = listed(
            repository,
            SnapshotListFilter::sandbox_snapshots(Some("sandbox-1".to_string()), None),
        )
        .await;
        assert_eq!(ids, vec![sandbox_one.clone()]);

        let ids = listed(
            repository,
            SnapshotListFilter::sandbox_snapshots(None, Some("team/sandbox-one:v1".to_string())),
        )
        .await;
        assert_eq!(ids, vec![sandbox_one.clone()]);

        let ids = listed(
            repository,
            SnapshotListFilter::sandbox_snapshots(None, Some(format!("{sandbox_one}:v1"))),
        )
        .await;
        assert_eq!(ids, vec![sandbox_one.clone()]);

        let ids = listed(
            repository,
            SnapshotListFilter::sandbox_snapshots(
                Some("sandbox-2".to_string()),
                Some("sandbox-one".to_string()),
            ),
        )
        .await;
        assert!(ids.is_empty());

        let ids = listed(
            repository,
            SnapshotListFilter {
                template_statuses: Some(vec![TemplateBuildStatus::Error]),
                ..SnapshotListFilter::templates()
            },
        )
        .await;
        assert_eq!(ids, vec![errored_template]);

        let ids = listed(
            repository,
            SnapshotListFilter {
                alias_prefix: Some("sandbox-".to_string()),
                sources: Some(vec![SnapshotSourceKind::Sandbox]),
                snapshot_ids: Some(vec![sandbox_two.clone(), template_alpha]),
                ..SnapshotListFilter::default()
            },
        )
        .await;
        assert_eq!(ids, vec![sandbox_two]);
    }

    #[tokio::test]
    async fn get_validates_aliases_and_misses_unknown_ids() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        // Neither a UUID nor a valid alias.
        let error = repository.get("../../etc/passwd").await.unwrap_err();
        assert!(matches!(error, RepositoryError::InvalidRequest { .. }));
        let unknown = SnapshotId::generate().to_string();
        assert!(repository.get(&unknown).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn aliases_belong_to_one_live_snapshot() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let template = SnapshotPublishSource::Template;
        let first = committed(repository, Some("shared"), template.clone())
            .await
            .unwrap();
        let error = committed(repository, Some("shared"), template.clone())
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepositoryError::AliasConflict { existing, .. } if existing == first)
        );
        // The losing commit leaves no record behind.
        assert_eq!(
            listed(repository, SnapshotListFilter::matches_all()).await,
            std::slice::from_ref(&first)
        );
        assert_eq!(
            repository.resolve_alias("shared").await.unwrap(),
            Some(first.clone())
        );

        // A name whose record is gone is stale and can be claimed again.
        repository
            .delete_document(DocumentKey::SnapshotRecord(first))
            .await
            .unwrap();
        assert_eq!(repository.resolve_alias("shared").await.unwrap(), None);
        let second = committed(repository, Some("shared"), template)
            .await
            .unwrap();
        assert_eq!(repository.get("shared").await.unwrap().unwrap().id, second);

        // Deleting by alias removes the binding with the record.
        repository.delete("shared").await.unwrap();
        assert!(repository.get(&second.to_string()).await.unwrap().is_none());
        assert!(repository
            .get_document(DocumentKey::SnapshotAlias(
                SnapshotAlias::parse("shared").unwrap()
            ))
            .await
            .unwrap()
            .is_none());
    }

    /// A sandbox capture's alias must not resolve until its publication
    /// commits: a start that races the upload would otherwise load a record
    /// with no committed artifacts.
    #[tokio::test]
    async fn sandbox_publication_binds_its_alias_only_at_commit() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let metadata = metadata(
            Some("still-publishing"),
            SnapshotPublishSource::Sandbox {
                source_sandbox_id: "sandbox-1".to_owned(),
                source_sandbox_metadata: None,
            },
        );
        repository
            .create(SnapshotRecord::sandbox_publishing(&metadata, None))
            .await
            .unwrap();

        // Mid-publication the record is readable by ID (polls need it), but
        // its alias resolves to nothing.
        let pending = repository
            .get(&metadata.id.to_string())
            .await
            .unwrap()
            .expect("pending record is readable by id");
        assert!(pending.committed.is_none());
        assert!(repository.get("still-publishing").await.unwrap().is_none());
        assert_eq!(
            repository.resolve_alias("still-publishing").await.unwrap(),
            None
        );

        commit(repository, &metadata, CommittedSnapshot::mock())
            .await
            .unwrap();

        assert_eq!(
            repository.resolve_alias("still-publishing").await.unwrap(),
            Some(metadata.id.clone())
        );
        assert_eq!(
            repository
                .get("still-publishing")
                .await
                .unwrap()
                .unwrap()
                .id,
            metadata.id
        );
    }

    #[tokio::test]
    async fn committed_snapshots_cannot_be_committed_again() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let metadata = metadata(None, SnapshotPublishSource::Template);
        commit(repository.as_ref(), &metadata, CommittedSnapshot::mock())
            .await
            .unwrap();
        let error = commit(repository.as_ref(), &metadata, CommittedSnapshot::mock())
            .await
            .unwrap_err();
        assert!(matches!(error, RepositoryError::InvalidRequest { .. }));
    }

    #[tokio::test]
    async fn template_builds_being_deleted_cannot_be_committed() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let metadata = metadata(None, SnapshotPublishSource::Template);
        let mut record =
            SnapshotRecord::template_waiting(metadata.id.clone(), None, Default::default());
        // A delete that stopped right after marking the record.
        record.deleting = true;
        repository
            .put_document(
                DocumentKey::SnapshotRecord(metadata.id.clone()),
                encode_record(&record).unwrap(),
            )
            .await
            .unwrap();
        let error = commit(repository.as_ref(), &metadata, CommittedSnapshot::mock())
            .await
            .unwrap_err();
        assert!(matches!(error, RepositoryError::InvalidRequest { .. }));
        let record = read_record(repository.as_ref(), &metadata.id)
            .await
            .unwrap()
            .unwrap();
        assert!(record.deleting && record.committed.is_none());
    }

    #[tokio::test]
    async fn a_sandbox_commit_with_no_pre_created_record_fails_instead_of_resurrecting() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let sandbox = SnapshotPublishSource::Sandbox {
            source_sandbox_id: "src-sandbox".to_string(),
            source_sandbox_metadata: None,
        };
        let metadata = metadata(Some("late-upload"), sandbox);
        // Sandbox captures always pre-create a `Publishing` record via
        // `SnapshotManager::begin_publication` before the detached upload
        // commits it. No record here means a delete removed it (and its
        // files) while the upload was still running; `commit` must not
        // recreate the snapshot from a late-finishing upload.
        let error = commit(repository.as_ref(), &metadata, CommittedSnapshot::mock())
            .await
            .unwrap_err();
        assert!(matches!(error, RepositoryError::SnapshotNotFound { .. }));
        assert!(read_record(repository.as_ref(), &metadata.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(repository.resolve_alias("late-upload").await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_builder_starts_each_template_build() {
        let tempdir = TempDir::new().unwrap();
        let id = SnapshotId::generate();
        repository(tempdir.path())
            .create(SnapshotRecord::template_waiting(
                id.clone(),
                None,
                Default::default(),
            ))
            .await
            .unwrap();
        let mut starts = Vec::new();
        for _ in 0..16 {
            // Separate repositories stand in for separate nodes.
            let repository = repository(tempdir.path());
            let id = id.clone();
            starts.push(tokio::spawn(async move {
                repository.try_start_build(&id).await
            }));
        }
        let mut started = 0;
        for start in starts {
            match start.await.unwrap() {
                Ok(_) => started += 1,
                Err(RepositoryError::InvalidRequest { .. }) => {}
                Err(error) => panic!("unexpected error: {error}"),
            }
        }
        assert_eq!(started, 1);
    }

    #[tokio::test]
    async fn startup_manifests_never_revive_deleted_snapshots() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let info = MemoryStartupPackInfo {
            pack_size: 1,
            mem_virtual_size: 4096,
            index_sha256: "digest".to_owned(),
        };
        let id = committed(repository, None, SnapshotPublishSource::Template)
            .await
            .unwrap();
        assert!(attach_startup_manifest(repository, &id, info.clone())
            .await
            .unwrap());
        // Attaching again keeps the first descriptor.
        let other = MemoryStartupPackInfo {
            pack_size: 2,
            ..info.clone()
        };
        assert!(attach_startup_manifest(repository, &id, other)
            .await
            .unwrap());
        let record = repository.get(&id.to_string()).await.unwrap().unwrap();
        assert_eq!(record.committed.unwrap().memory_startup, Some(info.clone()));

        repository.delete(&id.to_string()).await.unwrap();
        assert!(!attach_startup_manifest(repository, &id, info)
            .await
            .unwrap());
        assert!(repository.get(&id.to_string()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn startup_manifests_are_not_attached_once_a_delete_starts() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let id = committed(repository, None, SnapshotPublishSource::Template)
            .await
            .unwrap();
        // A delete that stopped right after marking the record.
        update_record(repository, &id, |_, record| {
            let mut record = record.expect("committed record");
            record.deleting = true;
            Ok((Some(record), ()))
        })
        .await
        .unwrap();

        let info = MemoryStartupPackInfo {
            pack_size: 1,
            mem_virtual_size: 4096,
            index_sha256: "digest".to_owned(),
        };
        assert!(!attach_startup_manifest(repository, &id, info)
            .await
            .unwrap());
        repository.delete(&id.to_string()).await.unwrap();
        assert!(repository.get(&id.to_string()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn snapshots_being_deleted_are_hidden_until_the_delete_finishes() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let id = committed(repository, Some("hidden"), SnapshotPublishSource::Template)
            .await
            .unwrap();
        // A delete that failed after marking the record.
        update_record(repository, &id, |_, record| {
            let mut record = record.expect("committed record");
            record.deleting = true;
            Ok((Some(record), ()))
        })
        .await
        .unwrap();

        assert!(repository.get(&id.to_string()).await.unwrap().is_none());
        assert!(repository.get("hidden").await.unwrap().is_none());
        assert_eq!(repository.resolve_alias("hidden").await.unwrap(), None);
        assert!(repository
            .list(SnapshotListFilter::default())
            .await
            .unwrap()
            .is_empty());

        assert!(matches!(
            repository.try_start_build(&id).await.unwrap_err(),
            RepositoryError::SnapshotNotFound { .. }
        ));
        assert!(matches!(
            repository
                .mark_build_error(&id, TemplateBuildErrorReason::new("late"))
                .await
                .unwrap_err(),
            RepositoryError::SnapshotNotFound { .. }
        ));

        // An alias still pointing at the record finds it for a retry.
        repository.delete("hidden").await.unwrap();
        assert!(read_record(repository, &id).await.unwrap().is_none());
        assert!(repository
            .get_document(DocumentKey::SnapshotAlias(
                SnapshotAlias::parse("hidden").unwrap()
            ))
            .await
            .unwrap()
            .is_none());
    }

    /// Leaves `id` as a delete that stopped right after marking the record.
    async fn mark_deleting(repository: &dyn Repository, id: &SnapshotId) {
        update_record(repository, id, |_, record| {
            let mut record = record.expect("committed record");
            record.deleting = true;
            Ok((Some(record), ()))
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn aliases_of_snapshots_being_deleted_can_be_claimed_again() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let template = SnapshotPublishSource::Template;
        let first = committed(repository, Some("reused"), template.clone())
            .await
            .unwrap();
        mark_deleting(repository, &first).await;

        // A new registration takes the name over...
        let second = SnapshotId::generate();
        repository
            .create(SnapshotRecord::template_waiting(
                second.clone(),
                Some(SnapshotAlias::parse("reused").unwrap()),
                Default::default(),
            ))
            .await
            .unwrap();
        assert_eq!(
            repository.resolve_alias("reused").await.unwrap(),
            Some(second.clone())
        );

        // ...and finishing the first delete leaves it in place.
        repository.delete(&first.to_string()).await.unwrap();
        assert!(read_record(repository, &first).await.unwrap().is_none());
        assert_eq!(
            repository.resolve_alias("reused").await.unwrap(),
            Some(second.clone())
        );

        // Committing a snapshot under the name claims it the same way.
        mark_deleting(repository, &second).await;
        let third = committed(repository, Some("reused"), template)
            .await
            .unwrap();
        assert_eq!(
            repository.resolve_alias("reused").await.unwrap(),
            Some(third)
        );
    }

    #[tokio::test]
    async fn deletes_that_fail_partway_release_the_alias() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let template = SnapshotPublishSource::Template;
        let id = committed(repository, Some("released"), template.clone())
            .await
            .unwrap();
        // A file where the snapshot directory belongs makes removing it fail.
        let snapshot_dir = tempdir.path().join("repository/snapshots");
        std::fs::create_dir_all(&snapshot_dir).unwrap();
        std::fs::write(snapshot_dir.join(id.to_string()), b"").unwrap();
        repository.delete(&id.to_string()).await.unwrap_err();

        assert!(
            read_record(repository, &id)
                .await
                .unwrap()
                .unwrap()
                .deleting
        );
        assert!(repository
            .get_document(DocumentKey::SnapshotAlias(
                SnapshotAlias::parse("released").unwrap()
            ))
            .await
            .unwrap()
            .is_none());
        let reused = committed(repository, Some("released"), template)
            .await
            .unwrap();
        assert_eq!(
            repository.resolve_alias("released").await.unwrap(),
            Some(reused)
        );

        // Retrying by ID finishes the delete.
        std::fs::remove_file(snapshot_dir.join(id.to_string())).unwrap();
        repository.delete(&id.to_string()).await.unwrap();
        assert!(read_record(repository, &id).await.unwrap().is_none());
    }

    /// A committed template build, named or unnamed.
    async fn template_build(repository: &dyn Repository, alias: Option<&str>) -> SnapshotId {
        committed(repository, alias, SnapshotPublishSource::Template)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn replace_template_alias_moves_the_name_and_supersedes_the_old_build() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let alias = SnapshotAlias::parse("app").unwrap();
        let old = template_build(repository, Some("app")).await;
        let new = template_build(repository, None).await;

        repository
            .replace_template_alias(&alias, &old, &new)
            .await
            .unwrap();
        // A retry after the swap finished changes nothing and still succeeds.
        repository
            .replace_template_alias(&alias, &old, &new)
            .await
            .unwrap();

        assert_eq!(
            repository.resolve_alias("app").await.unwrap(),
            Some(new.clone())
        );
        let old_record = repository.get(&old.to_string()).await.unwrap().unwrap();
        assert_eq!(old_record.superseded_by, Some(new.clone()));
        assert_eq!(old_record.alias, None);
        let new_record = repository.get(&new.to_string()).await.unwrap().unwrap();
        assert_eq!(new_record.alias, Some(alias));
        assert_eq!(new_record.superseded_by, None);

        let visible = SnapshotListFilter {
            hide_superseded: true,
            ..SnapshotListFilter::templates()
        };
        assert_eq!(listed(repository, visible).await, vec![new.clone()]);
        assert_eq!(
            listed(repository, SnapshotListFilter::templates())
                .await
                .len(),
            2
        );
        // The superseded build stays readable by ID.
        assert!(repository.get(&old.to_string()).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn replace_template_alias_refuses_a_name_that_moved_to_another_build() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let alias = SnapshotAlias::parse("app").unwrap();
        let old = template_build(repository, Some("app")).await;
        let first = template_build(repository, None).await;
        let second = template_build(repository, None).await;
        repository
            .replace_template_alias(&alias, &old, &first)
            .await
            .unwrap();

        let error = repository
            .replace_template_alias(&alias, &old, &second)
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            RepositoryError::AliasConflict { ref existing, .. } if *existing == first
        ));
        assert_eq!(
            repository.resolve_alias("app").await.unwrap(),
            Some(first.clone())
        );
        let second_record = repository.get(&second.to_string()).await.unwrap().unwrap();
        assert_eq!(second_record.alias, None);
    }

    #[tokio::test]
    async fn replace_template_alias_refuses_an_unfinished_replacement_and_keeps_the_name() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let alias = SnapshotAlias::parse("app").unwrap();
        let old = template_build(repository, Some("app")).await;
        let waiting = SnapshotId::generate();
        repository
            .create(SnapshotRecord::template_waiting(
                waiting.clone(),
                None,
                Default::default(),
            ))
            .await
            .unwrap();

        for replacement in [waiting, SnapshotId::generate()] {
            let error = repository
                .replace_template_alias(&alias, &old, &replacement)
                .await
                .unwrap_err();
            assert!(matches!(error, RepositoryError::InvalidRequest { .. }));
        }

        assert_eq!(
            repository.resolve_alias("app").await.unwrap(),
            Some(old.clone())
        );
        let old_record = repository.get(&old.to_string()).await.unwrap().unwrap();
        assert_eq!(old_record.superseded_by, None);
    }

    #[tokio::test]
    async fn deleting_a_superseded_build_leaves_its_replacement_named() {
        let tempdir = TempDir::new().unwrap();
        let repository = repository(tempdir.path());
        let repository = repository.as_ref();
        let alias = SnapshotAlias::parse("app").unwrap();
        let old = template_build(repository, Some("app")).await;
        let new = template_build(repository, None).await;
        repository
            .replace_template_alias(&alias, &old, &new)
            .await
            .unwrap();

        repository.delete(&old.to_string()).await.unwrap();

        assert_eq!(repository.resolve_alias("app").await.unwrap(), Some(new));
    }
}
