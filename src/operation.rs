//! Opt-in asynchronous sandbox operations: the record a client polls, the
//! progress the work reports into it, and the cancellation a DELETE signals.
//!
//! A client that sends `?async=true` to a create or resume endpoint gets `202`
//! with the sandbox id at once. The work runs in a task detached from the
//! request, so a dropped connection cannot cancel it, and reports into one
//! [`OperationRecord`] that `GET /sandboxes/{id}` serves:
//!
//! - `stage` names the phase the work is in and `stage_at` says when it began;
//! - `bytes_done` / `bytes_total` count image layer bytes while they are copied;
//! - `status` is `creating`/`resuming` until the work ends, then `running` or
//!   `failed` (with `error`).
//!
//! Progress moves only when the work does: a stage call or a byte count. There
//! is no timer, so a record that stops changing means the work stopped.
//!
//! Work code does not take a handle. [`scope`] installs the operation as a task
//! local, and [`stage`], [`add_bytes_total`], [`add_bytes_done`] and
//! [`cancelled`] reach it from anywhere underneath; outside a scope they do
//! nothing. A task spawned from inside work must re-enter the scope with
//! [`spawn`] (or by passing [`current`] along), because task locals do not
//! cross `tokio::spawn`.
//!
//! A snapshot publication reports the same way, through [`UploadProgress`]:
//! the bytes of its files uploaded so far and the bytes it has queued. It is
//! carried in its own task local ([`scope_upload`]) so the repository backends
//! count what they move without knowing who asked.
//!
//! Records survive a restart through [`LocalKvStore`]; an operation that was in
//! flight when the node stopped comes back `failed`, since its work died with
//! the process.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::Instrument;
use tracing::{debug, warn};

use crate::local_store::{LocalKvStore, LocalStoreDurability};
use crate::types::SandboxId;

/// How long a finished record stays readable.
const FINISHED_RETENTION: Duration = Duration::hours(1);

/// Error recorded for work that a restart cut off.
const INTERRUPTED_BY_RESTART: &str = "the node restarted while the operation was in flight";

const KEY_PREFIX: &str = "op/";

/// What the work does to the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    /// A new sandbox from a snapshot, template or image.
    Create,
    /// A paused sandbox brought back.
    Resume,
}

/// Where the work stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Creating,
    Resuming,
    Running,
    Failed,
}

impl OperationStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Running | Self::Failed)
    }
}

/// One asynchronous operation as clients see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub sandbox_id: SandboxId,
    pub kind: OperationKind,
    pub status: OperationStatus,
    /// The caller's create identity, when it sent one.
    pub request_key: Option<String>,
    /// Template, snapshot or image the sandbox comes from. Lets a poll describe
    /// a sandbox that does not exist yet.
    pub template_id: String,
    /// Shape of the sandbox, 0 while unknown.
    pub cpu_count: u32,
    pub memory_mib: u32,
    pub disk_size_mib: u32,
    pub started_at: DateTime<Utc>,
    pub stage: Option<String>,
    pub stage_at: Option<DateTime<Utc>>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    /// HTTP status the synchronous endpoint would have answered the failure with.
    pub error_code: Option<u16>,
}

/// What a caller knows when it starts an operation.
#[derive(Clone, Debug)]
pub struct NewOperation {
    pub sandbox_id: SandboxId,
    pub kind: OperationKind,
    pub request_key: Option<String>,
    pub template_id: String,
    pub cpu_count: u32,
    pub memory_mib: u32,
    pub disk_size_mib: u32,
}

/// Live state of one operation, shared by the registry, the work and pollers.
#[derive(Clone)]
pub struct OperationHandle(Arc<Inner>);

struct Inner {
    record: Mutex<OperationRecord>,
    cancel: watch::Sender<bool>,
    done: watch::Sender<bool>,
}

impl OperationHandle {
    fn new(record: OperationRecord) -> Self {
        let finished = record.status.is_terminal();
        Self(Arc::new(Inner {
            record: Mutex::new(record),
            cancel: watch::channel(false).0,
            done: watch::channel(finished).0,
        }))
    }

    pub fn record(&self) -> OperationRecord {
        self.lock().clone()
    }

    pub fn sandbox_id(&self) -> SandboxId {
        self.lock().sandbox_id
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OperationRecord> {
        self.0.record.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enters stage `name`. Re-entering the stage the work is already in is not
    /// progress and changes nothing.
    pub fn stage(&self, name: &str) {
        let mut record = self.lock();
        if record.status.is_terminal() || record.stage.as_deref() == Some(name) {
            return;
        }
        debug!(sandbox_id = %record.sandbox_id, stage = name, "operation stage");
        record.stage = Some(name.to_owned());
        record.stage_at = Some(Utc::now());
    }

    /// Adds `bytes` to the total the work expects to move.
    pub fn add_bytes_total(&self, bytes: u64) {
        let mut record = self.lock();
        record.bytes_total = Some(record.bytes_total.unwrap_or(0).saturating_add(bytes));
        record.bytes_done.get_or_insert(0);
    }

    /// Adds `bytes` that were moved.
    pub fn add_bytes_done(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut record = self.lock();
        record.bytes_done = Some(record.bytes_done.unwrap_or(0).saturating_add(bytes));
    }

    /// Takes back `bytes` that were counted for work that has to be redone.
    pub fn sub_bytes_done(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut record = self.lock();
        record.bytes_done = Some(record.bytes_done.unwrap_or(0).saturating_sub(bytes));
    }

    /// Asks the work to stop and clean up after itself.
    pub fn cancel(&self) {
        self.0.cancel.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.cancel.borrow()
    }

    /// Resolves once [`Self::cancel`] was called.
    pub async fn cancelled(&self) {
        let mut rx = self.0.cancel.subscribe();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }

    /// Resolves once the operation reached `running` or `failed`.
    pub async fn finished(&self) {
        let mut rx = self.0.done.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }

    fn finish(&self, outcome: Result<(), (u16, String)>) -> bool {
        let mut record = self.lock();
        if record.status.is_terminal() {
            return false;
        }
        record.finished_at = Some(Utc::now());
        match outcome {
            Ok(()) => {
                record.status = OperationStatus::Running;
                record.stage = Some("running".to_owned());
                record.stage_at = record.finished_at;
            }
            Err((code, message)) => {
                record.status = OperationStatus::Failed;
                record.error_code = Some(code);
                record.error = Some(message);
            }
        }
        drop(record);
        self.0.done.send_replace(true);
        true
    }
}

tokio::task_local! {
    static CURRENT: OperationHandle;
}

/// The operation the calling task works for, if any.
pub fn current() -> Option<OperationHandle> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Runs `future` as work of `handle`.
pub async fn scope<F: Future>(handle: OperationHandle, future: F) -> F::Output {
    CURRENT.scope(handle, future).await
}

/// `tokio::spawn` that keeps the caller's operation and tracing span, so the
/// task's stages nest under the caller's in a trace.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let future = future.in_current_span();
    match current() {
        Some(handle) => tokio::spawn(scope(handle, future)),
        None => tokio::spawn(future),
    }
}

/// Enters stage `name` of the current operation.
pub fn stage(name: &str) {
    if let Some(handle) = current() {
        handle.stage(name);
    }
}

/// A span named after stage `name`, for work that is part of a stage the
/// operation record already reports (or none). Run the work inside it
/// (`Instrument::instrument`, or `Span::in_scope` for synchronous work) so it
/// shows as a child span in a trace.
pub fn trace_stage(name: &'static str) -> tracing::Span {
    tracing::info_span!(
        "stage",
        otel.name = name,
        stage = name,
        otel.status_code = tracing::field::Empty
    )
}

/// Enters stage `name` and returns its span; see [`trace_stage`].
pub fn stage_span(name: &'static str) -> tracing::Span {
    stage(name);
    trace_stage(name)
}

/// Runs `work` as stage `name`: [`stage`] plus a span named after it, marked
/// as an error when `work` fails.
pub async fn staged<T, E>(
    name: &'static str,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let span = stage_span(name);
    let result = work.instrument(span.clone()).await;
    if result.is_err() {
        span.record("otel.status_code", "ERROR");
    }
    result
}

/// See [`OperationHandle::add_bytes_total`].
pub fn add_bytes_total(bytes: u64) {
    if let Some(handle) = current() {
        handle.add_bytes_total(bytes);
    }
}

/// See [`OperationHandle::add_bytes_done`].
pub fn add_bytes_done(bytes: u64) {
    if let Some(handle) = current() {
        handle.add_bytes_done(bytes);
    }
}

/// Resolves when the current operation is cancelled; never without one.
pub async fn cancelled() {
    match current() {
        Some(handle) => handle.cancelled().await,
        None => std::future::pending().await,
    }
}

/// The current operation was cancelled while `or_cancelled` waited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

/// Runs `future` unless the current operation is cancelled first, in which case
/// it is dropped. Only for futures whose drop releases everything they hold.
pub async fn or_cancelled<F: Future>(future: F) -> Result<F::Output, Cancelled> {
    tokio::select! {
        output = future => Ok(output),
        () = cancelled() => Err(Cancelled),
    }
}

/// Bytes of one snapshot publication's files that are uploaded, and bytes it
/// has queued so far.
///
/// `total` grows as each file is prepared for upload (layers are hashed or
/// recontainerized first, so their final sizes are not known earlier), and
/// `uploaded` moves only when bytes do: a file counts in full once its upload
/// returns, and an upload that reports its position while it runs
/// ([`upload_inflight`]) counts that position as well. `uploaded` never moves
/// backwards, even when a backend restarts a file's upload from byte zero.
#[derive(Default)]
pub struct UploadProgress {
    total: AtomicU64,
    completed: AtomicU64,
    inflight: AtomicU64,
    high: AtomicU64,
}

impl UploadProgress {
    fn expect(&self, bytes: u64) {
        self.total.fetch_add(bytes, Ordering::Relaxed);
    }

    fn complete(&self, bytes: u64) {
        let completed = self.completed.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.inflight.store(0, Ordering::Relaxed);
        self.high.fetch_max(completed, Ordering::Relaxed);
    }

    fn set_inflight(&self, position: u64) {
        self.inflight.store(position, Ordering::Relaxed);
        self.high.fetch_max(
            self.completed
                .load(Ordering::Relaxed)
                .saturating_add(position),
            Ordering::Relaxed,
        );
    }

    /// `(uploaded, total)`.
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.high.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

tokio::task_local! {
    static UPLOAD: Arc<UploadProgress>;
}

/// Runs `future` as the upload of the publication `progress` describes.
pub async fn scope_upload<F: Future>(progress: Arc<UploadProgress>, future: F) -> F::Output {
    UPLOAD.scope(progress, future).await
}

/// A file of `bytes` is about to be uploaded.
pub fn upload_expected(bytes: u64) {
    let _ = UPLOAD.try_with(|progress| progress.expect(bytes));
}

/// A file of `bytes` finished uploading (or was already stored).
pub fn upload_completed(bytes: u64) {
    let _ = UPLOAD.try_with(|progress| progress.complete(bytes));
}

/// The file being uploaded has `position` bytes handed to the store so far.
pub fn upload_inflight(position: u64) {
    let _ = UPLOAD.try_with(|progress| progress.set_inflight(position));
}

/// The progress of the publication the calling task uploads for, if any.
pub fn current_upload() -> Option<Arc<UploadProgress>> {
    UPLOAD.try_with(Arc::clone).ok()
}

/// Result of [`OperationRegistry::begin`].
pub enum Begin {
    /// A new record; the caller owns the work.
    Started(OperationHandle),
    /// An unfinished operation already exists for this sandbox.
    Existing(OperationHandle),
}

/// Every operation this node knows, in memory and on disk.
pub struct OperationRegistry {
    operations: Mutex<HashMap<SandboxId, OperationHandle>>,
    store: Option<LocalKvStore>,
}

impl OperationRegistry {
    /// A registry that forgets everything on restart.
    pub fn in_memory() -> Self {
        Self {
            operations: Mutex::default(),
            store: None,
        }
    }

    /// Opens the registry stored at `path`, failing operations a restart cut off.
    pub async fn open(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let store = LocalKvStore::open(path, LocalStoreDurability::Wal).await?;
        let mut operations = HashMap::new();
        let now = Utc::now();
        for (key, bytes) in store.entries().await? {
            let record = match serde_json::from_slice::<OperationRecord>(&bytes) {
                Ok(record) => record,
                Err(error) => {
                    warn!(%error, "dropping unreadable operation record");
                    store.delete(key).await?;
                    continue;
                }
            };
            let mut record = record;
            if !record.status.is_terminal() {
                record.status = OperationStatus::Failed;
                record.finished_at = Some(now);
                record.error_code = Some(500);
                record.error = Some(INTERRUPTED_BY_RESTART.to_owned());
                store
                    .put(key.clone(), serde_json::to_vec(&record)?)
                    .await
                    .context("record the interrupted operation")?;
            } else if record
                .finished_at
                .is_some_and(|at| now - at > FINISHED_RETENTION)
            {
                store.delete(key).await?;
                continue;
            }
            operations.insert(record.sandbox_id, OperationHandle::new(record));
        }
        Ok(Self {
            operations: Mutex::new(operations),
            store: Some(store),
        })
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<SandboxId, OperationHandle>> {
        self.operations.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn handle(&self, sandbox_id: SandboxId) -> Option<OperationHandle> {
        self.map().get(&sandbox_id).cloned()
    }

    pub fn record(&self, sandbox_id: SandboxId) -> Option<OperationRecord> {
        self.handle(sandbox_id).map(|handle| handle.record())
    }

    /// The operation started under create identity `key`.
    pub fn find_by_request_key(&self, key: &str) -> Option<OperationHandle> {
        self.map()
            .values()
            .find(|handle| handle.lock().request_key.as_deref() == Some(key))
            .cloned()
    }

    /// Records a new operation unless one is still unfinished for the sandbox.
    ///
    /// A finished record of an earlier operation on the same sandbox is replaced.
    /// The caller persists the new record with [`Self::persist`] and runs the
    /// work.
    pub fn begin(&self, new: NewOperation) -> Begin {
        let mut operations = self.map();
        let now = Utc::now();
        operations.retain(|_, handle| {
            handle
                .lock()
                .finished_at
                .is_none_or(|at| now - at <= FINISHED_RETENTION)
        });
        if let Some(existing) = operations.get(&new.sandbox_id) {
            if !existing.lock().status.is_terminal() {
                return Begin::Existing(existing.clone());
            }
        }
        let handle = OperationHandle::new(OperationRecord {
            sandbox_id: new.sandbox_id,
            kind: new.kind,
            status: match new.kind {
                OperationKind::Create => OperationStatus::Creating,
                OperationKind::Resume => OperationStatus::Resuming,
            },
            request_key: new.request_key,
            template_id: new.template_id,
            cpu_count: new.cpu_count,
            memory_mib: new.memory_mib,
            disk_size_mib: new.disk_size_mib,
            started_at: now,
            stage: None,
            stage_at: None,
            bytes_done: None,
            bytes_total: None,
            finished_at: None,
            error: None,
            error_code: None,
        });
        operations.insert(new.sandbox_id, handle.clone());
        Begin::Started(handle)
    }

    /// Writes the operation's current record to disk.
    pub async fn persist(&self, handle: &OperationHandle) {
        let Some(store) = &self.store else { return };
        let record = handle.record();
        let key = format!("{KEY_PREFIX}{}", record.sandbox_id);
        let result = match serde_json::to_vec(&record) {
            Ok(bytes) => store.put(key, bytes).await,
            Err(error) => Err(error.into()),
        };
        if let Err(error) = result {
            warn!(sandbox_id = %record.sandbox_id, %error, "failed to persist operation record");
        }
    }

    /// Ends the operation successfully or with the HTTP status and message the
    /// synchronous endpoint would have answered.
    pub async fn finish(&self, handle: &OperationHandle, outcome: Result<(), (u16, String)>) {
        if handle.finish(outcome) {
            self.persist(handle).await;
        }
    }

    /// Fails and cancels every operation that has not finished yet.
    ///
    /// The server calls this before shutting down the orchestrator. Shutdown
    /// preserves sandboxes by waiting for creates to leave their transitional
    /// state; without closing the operation first, that wait can turn an
    /// in-flight create into a successful `running` record just before the
    /// process exits.
    pub async fn fail_in_flight(&self) {
        let handles: Vec<_> = self.map().values().cloned().collect();
        for handle in handles {
            if handle.finish(Err((500, INTERRUPTED_BY_RESTART.to_owned()))) {
                handle.cancel();
                self.persist(&handle).await;
            }
        }
    }

    /// Cancels the sandbox's unfinished operation and waits for the work to end.
    ///
    /// Returns whether there was one.
    pub async fn cancel(&self, sandbox_id: SandboxId, wait: std::time::Duration) -> bool {
        let Some(handle) = self.handle(sandbox_id) else {
            return false;
        };
        if handle.record().status.is_terminal() {
            return false;
        }
        handle.cancel();
        if tokio::time::timeout(wait, handle.finished()).await.is_err() {
            warn!(%sandbox_id, "cancelled operation did not end in time");
        }
        true
    }

    /// Forgets the sandbox's record, for a sandbox that was deleted.
    pub async fn remove(&self, sandbox_id: SandboxId) {
        if self.map().remove(&sandbox_id).is_none() {
            return;
        }
        if let Some(store) = &self.store {
            if let Err(error) = store.delete(format!("{KEY_PREFIX}{sandbox_id}")).await {
                warn!(%sandbox_id, %error, "failed to remove operation record");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_operation(kind: OperationKind) -> NewOperation {
        NewOperation {
            sandbox_id: SandboxId::new(),
            kind,
            request_key: Some("req-1".to_owned()),
            template_id: "tpl".to_owned(),
            cpu_count: 0,
            memory_mib: 0,
            disk_size_mib: 0,
        }
    }

    fn started(registry: &OperationRegistry, new: NewOperation) -> OperationHandle {
        match registry.begin(new) {
            Begin::Started(handle) => handle,
            Begin::Existing(_) => panic!("expected a new operation"),
        }
    }

    #[tokio::test]
    async fn stage_and_bytes_report_through_the_task_local_scope() {
        let registry = OperationRegistry::in_memory();
        let handle = started(&registry, new_operation(OperationKind::Create));

        // Outside a scope every call is a no-op.
        stage("ignored");
        add_bytes_done(5);
        assert_eq!(handle.record().stage, None);

        scope(handle.clone(), async {
            stage("download_layers");
            add_bytes_total(100);
            add_bytes_done(40);
            // A spawned task keeps the operation only through `spawn`.
            spawn(async { add_bytes_done(10) }).await.unwrap();
            tokio::spawn(async { add_bytes_done(1000) }).await.unwrap();
        })
        .await;

        let record = handle.record();
        assert_eq!(record.status, OperationStatus::Creating);
        assert_eq!(record.stage.as_deref(), Some("download_layers"));
        assert_eq!(
            (record.bytes_done, record.bytes_total),
            (Some(50), Some(100))
        );
    }

    #[tokio::test]
    async fn upload_progress_counts_files_and_never_moves_backwards() {
        // Outside a scope every call is a no-op.
        upload_expected(7);
        let progress = Arc::new(UploadProgress::default());
        scope_upload(Arc::clone(&progress), async {
            upload_expected(100);
            assert_eq!(current_upload().map(|p| p.snapshot()), Some((0, 100)));
            upload_inflight(30);
            upload_inflight(70);
            assert_eq!(progress.snapshot(), (70, 100));
            // A backend restarting the file from zero does not lose ground.
            upload_inflight(5);
            assert_eq!(progress.snapshot(), (70, 100));
            upload_completed(100);
            upload_expected(50);
            upload_inflight(20);
            assert_eq!(progress.snapshot(), (120, 150));
            upload_completed(50);
        })
        .await;
        assert_eq!(progress.snapshot(), (150, 150));
    }

    #[tokio::test]
    async fn re_entering_a_stage_does_not_move_its_start() {
        let registry = OperationRegistry::in_memory();
        let handle = started(&registry, new_operation(OperationKind::Create));
        handle.stage("boot");
        let first = handle.record().stage_at;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        handle.stage("boot");
        assert_eq!(handle.record().stage_at, first);
        handle.stage("wait_guest_agent");
        assert_ne!(handle.record().stage_at, first);
    }

    #[tokio::test]
    async fn begin_returns_the_unfinished_operation_and_replaces_a_finished_one() {
        let registry = OperationRegistry::in_memory();
        let new = new_operation(OperationKind::Resume);
        let first = started(&registry, new.clone());
        assert!(matches!(registry.begin(new.clone()), Begin::Existing(_)));
        registry.finish(&first, Ok(())).await;
        assert_eq!(first.record().status, OperationStatus::Running);
        let second = started(&registry, new);
        assert_eq!(second.record().status, OperationStatus::Resuming);
    }

    #[tokio::test]
    async fn finishing_twice_keeps_the_first_outcome() {
        let registry = OperationRegistry::in_memory();
        let handle = started(&registry, new_operation(OperationKind::Create));
        registry
            .finish(&handle, Err((400, "bad image".to_owned())))
            .await;
        registry.finish(&handle, Ok(())).await;
        let record = handle.record();
        assert_eq!(record.status, OperationStatus::Failed);
        assert_eq!(record.error.as_deref(), Some("bad image"));
        assert_eq!(record.error_code, Some(400));
        // A finished record takes no further stages.
        handle.stage("boot");
        assert_eq!(handle.record().stage, None);
    }

    #[tokio::test]
    async fn cancel_signals_the_work_and_waits_for_it_to_finish() {
        let registry = Arc::new(OperationRegistry::in_memory());
        let handle = started(&registry, new_operation(OperationKind::Create));
        let sandbox_id = handle.sandbox_id();
        let work = {
            let registry = Arc::clone(&registry);
            let handle = handle.clone();
            tokio::spawn(scope(handle.clone(), async move {
                let outcome = or_cancelled(std::future::pending::<()>()).await;
                assert_eq!(outcome, Err(Cancelled));
                registry
                    .finish(&handle, Err((409, "cancelled".to_owned())))
                    .await;
            }))
        };
        assert!(
            registry
                .cancel(sandbox_id, std::time::Duration::from_secs(5))
                .await
        );
        work.await.unwrap();
        assert_eq!(handle.record().status, OperationStatus::Failed);
        // Nothing left to cancel.
        assert!(
            !registry
                .cancel(sandbox_id, std::time::Duration::from_secs(5))
                .await
        );
        assert!(
            !registry
                .cancel(SandboxId::new(), std::time::Duration::from_secs(5))
                .await
        );
    }

    #[tokio::test]
    async fn find_by_request_key_returns_the_operation_started_under_it() {
        let registry = OperationRegistry::in_memory();
        let handle = started(&registry, new_operation(OperationKind::Create));
        assert_eq!(
            registry
                .find_by_request_key("req-1")
                .map(|h| h.sandbox_id()),
            Some(handle.sandbox_id())
        );
        assert!(registry.find_by_request_key("other").is_none());
    }

    #[tokio::test]
    async fn a_restart_fails_in_flight_operations_and_keeps_finished_ones() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("operations");
        let (in_flight, done) = {
            let registry = OperationRegistry::open(&path).await?;
            let in_flight = started(&registry, new_operation(OperationKind::Create));
            in_flight.stage("download_layers");
            in_flight.add_bytes_total(10);
            registry.persist(&in_flight).await;
            let mut other = new_operation(OperationKind::Resume);
            other.request_key = None;
            let done = started(&registry, other);
            registry.persist(&done).await;
            registry.finish(&done, Ok(())).await;
            (in_flight.sandbox_id(), done.sandbox_id())
        };

        let registry = OperationRegistry::open(&path).await?;
        let record = registry.record(in_flight).expect("interrupted record kept");
        assert_eq!(record.status, OperationStatus::Failed);
        assert_eq!(record.error.as_deref(), Some(INTERRUPTED_BY_RESTART));
        assert_eq!(record.stage.as_deref(), Some("download_layers"));
        assert_eq!(record.bytes_total, Some(10));
        assert_eq!(
            registry.record(done).map(|record| record.status),
            Some(OperationStatus::Running)
        );

        registry.remove(done).await;
        drop(registry);
        let registry = OperationRegistry::open(&path).await?;
        assert!(registry.record(done).is_none());
        assert!(registry.record(in_flight).is_some());
        Ok(())
    }
    #[tokio::test]
    async fn shutdown_fails_in_flight_before_late_success_can_overwrite_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("operations");
        let registry = OperationRegistry::open(&path).await?;
        let handle = started(&registry, new_operation(OperationKind::Create));
        registry.persist(&handle).await;

        let finished = started(&registry, new_operation(OperationKind::Resume));
        registry.persist(&finished).await;
        registry.finish(&finished, Ok(())).await;

        // Work that finished before shutdown began remains successful.
        registry.fail_in_flight().await;
        assert_eq!(finished.record().status, OperationStatus::Running);

        registry.fail_in_flight().await;
        assert_eq!(handle.record().status, OperationStatus::Failed);
        assert_eq!(
            handle.record().error.as_deref(),
            Some(INTERRUPTED_BY_RESTART)
        );

        // The detached work can still report success while shutdown drains it,
        // but a terminal restart failure must not be revived.
        registry.finish(&handle, Ok(())).await;
        assert_eq!(handle.record().status, OperationStatus::Failed);
        assert_eq!(
            handle.record().error.as_deref(),
            Some(INTERRUPTED_BY_RESTART)
        );

        drop(registry);
        let registry = OperationRegistry::open(&path).await?;
        let record = registry
            .record(handle.sandbox_id())
            .expect("record persisted");
        assert_eq!(record.status, OperationStatus::Failed);
        assert_eq!(record.error.as_deref(), Some(INTERRUPTED_BY_RESTART));
        Ok(())
    }
}
