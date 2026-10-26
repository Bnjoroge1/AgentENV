use super::*;
use crate::drive::crypto::{DriveKeyEnvelope, DRIVE_KEY_BYTES};
use crate::drive::engine::DriveEngine;
use crate::drive::state::{self, AllocationStage, StoredDrive};
use crate::local_store::{LocalKvBatchOp, LocalKvStore};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex as StdMutex};

struct CreateGate {
    state: StdMutex<CreateGateState>,
    wake: Condvar,
}

#[derive(Default)]
struct CreateGateState {
    blocked: bool,
    started: bool,
    finished: bool,
}
struct OpenGate {
    state: StdMutex<OpenGateState>,
    wake: Condvar,
}

#[derive(Default)]
struct OpenGateState {
    blocked_drive: Option<String>,
    started: bool,
    released: bool,
}

#[derive(Clone)]
struct MockEngine {
    inner: Arc<StdMutex<MockInner>>,
    create_gate: Arc<CreateGate>,
    open_gate: Arc<OpenGate>,
}

const MOCK_POOL_BINDING: &str = "name:mock-pool\nuuid:mock-pool-uuid";

struct MockInner {
    usage: PoolUsage,
    thin_volumes: HashMap<u32, String>,
    thin_mappings: HashSet<String>,
    mappers: HashMap<String, bool>,
    luks_headers: HashMap<String, String>,
    ledger: Option<u32>,
    events: Vec<String>,
    fail_pool: bool,
    fail_format: bool,
    fail_open: bool,
    fail_mkfs: bool,
    fail_close: bool,
    fail_delete: bool,
    probe_state: Option<LocalKvStore>,
    probes: Vec<String>,
}

impl MockEngine {
    fn new(usage: PoolUsage) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(MockInner {
                usage,
                thin_volumes: HashMap::new(),
                thin_mappings: HashSet::new(),
                mappers: HashMap::new(),
                luks_headers: HashMap::new(),
                ledger: None,
                events: Vec::new(),
                fail_pool: false,
                fail_format: false,
                fail_open: false,
                fail_mkfs: false,
                fail_close: false,
                fail_delete: false,
                probe_state: None,
                probes: Vec::new(),
            })),
            create_gate: Arc::new(CreateGate {
                state: StdMutex::new(CreateGateState::default()),
                wake: Condvar::new(),
            }),
            open_gate: Arc::new(OpenGate {
                state: StdMutex::new(OpenGateState::default()),
                wake: Condvar::new(),
            }),
        }
    }

    fn healthy() -> Self {
        Self::new(PoolUsage {
            data_used_blocks: 0,
            data_total_blocks: 100_000,
            data_block_size_bytes: 65_536,
            metadata_used_blocks: 0,
            metadata_total_blocks: 10_000,
            needs_check: false,
        })
    }

    fn set_usage(&self, usage: PoolUsage) {
        self.inner.lock().unwrap().usage = usage;
    }

    fn set_fail_format(&self, value: bool) {
        self.inner.lock().unwrap().fail_format = value;
    }

    fn set_fail_mkfs(&self, value: bool) {
        self.inner.lock().unwrap().fail_mkfs = value;
    }
    fn block_create_thin(&self) {
        let mut gate = self.create_gate.state.lock().unwrap();
        gate.blocked = true;
        gate.started = false;
        gate.finished = false;
    }

    fn wait_create_started(&self) {
        let mut gate = self.create_gate.state.lock().unwrap();
        while !gate.started {
            gate = self.create_gate.wake.wait(gate).unwrap();
        }
    }

    fn release_create_thin(&self) {
        let mut gate = self.create_gate.state.lock().unwrap();
        gate.blocked = false;
        self.create_gate.wake.notify_all();
    }

    fn wait_create_finished(&self) {
        let mut gate = self.create_gate.state.lock().unwrap();
        while !gate.finished {
            gate = self.create_gate.wake.wait(gate).unwrap();
        }
    }

    fn volume_ids(&self) -> HashSet<u32> {
        self.inner
            .lock()
            .unwrap()
            .thin_volumes
            .keys()
            .copied()
            .collect()
    }
    fn block_open_for(&self, drive_id: &str) {
        let mut gate = self.open_gate.state.lock().unwrap();
        gate.blocked_drive = Some(drive_id.to_owned());
        gate.started = false;
        gate.released = false;
    }

    fn wait_open_started(&self) {
        let mut gate = self.open_gate.state.lock().unwrap();
        while !gate.started {
            gate = self.open_gate.wake.wait(gate).unwrap();
        }
    }

    fn release_open(&self) {
        let mut gate = self.open_gate.state.lock().unwrap();
        gate.released = true;
        self.open_gate.wake.notify_all();
    }

    fn set_fail_close(&self, value: bool) {
        self.inner.lock().unwrap().fail_close = value;
    }

    fn set_fail_delete(&self, value: bool) {
        self.inner.lock().unwrap().fail_delete = value;
    }

    fn probe_state(&self, store: LocalKvStore) {
        self.inner.lock().unwrap().probe_state = Some(store);
    }

    fn probes(&self) -> Vec<String> {
        self.inner.lock().unwrap().probes.clone()
    }

    fn events(&self) -> Vec<String> {
        self.inner.lock().unwrap().events.clone()
    }

    fn has_mapping(&self, name: &str) -> bool {
        self.inner.lock().unwrap().thin_mappings.contains(name)
    }

    fn has_mapper(&self, name: &str) -> bool {
        self.inner.lock().unwrap().mappers.contains_key(name)
    }

    fn mapper_read_only(&self, name: &str) -> Option<bool> {
        self.inner.lock().unwrap().mappers.get(name).copied()
    }

    fn volume_count(&self) -> usize {
        self.inner.lock().unwrap().thin_volumes.len()
    }

    fn has_volume(&self, dev_id: u32) -> bool {
        self.inner
            .lock()
            .unwrap()
            .thin_volumes
            .contains_key(&dev_id)
    }

    fn add_mapping(&self, name: String, dev_id: u32) {
        let mut inner = self.inner.lock().unwrap();
        inner.thin_volumes.insert(dev_id, name.clone());
        inner.thin_mappings.insert(name);
    }

    fn clear_devices(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.thin_mappings.clear();
        inner.mappers.clear();
    }

    fn add_inactive_luks_volume(&self, name: String, dev_id: u32, drive_id: String) {
        let mut inner = self.inner.lock().unwrap();
        inner.thin_volumes.insert(dev_id, name.clone());
        inner.luks_headers.insert(name, drive_id);
    }
    fn add_inactive_blank_volume(&self, name: String, dev_id: u32) {
        self.inner.lock().unwrap().thin_volumes.insert(dev_id, name);
    }

    fn set_luks_header(&self, name: String, drive_id: String) {
        self.inner
            .lock()
            .unwrap()
            .luks_headers
            .insert(name, drive_id);
    }

    fn ledger(&self) -> Option<u32> {
        self.inner.lock().unwrap().ledger
    }

    /// Directly set the durable ledger high-water mark for crash-window
    /// tests, bypassing `write_ledger`'s "already initialized" precondition.
    fn set_ledger(&self, value: Option<u32>) {
        self.inner.lock().unwrap().ledger = value;
    }

    /// Mark a mapper as open without going through `open_luks`, to model a
    /// crash left the LUKS mapper open (e.g. between `open_luks` and
    /// `close_luks` inside provisioning).
    fn mark_mapper_open(&self, mapper: String, read_only: bool) {
        self.inner.lock().unwrap().mappers.insert(mapper, read_only);
    }
}

impl DriveEngine for MockEngine {
    fn pool_usage(&self) -> Result<PoolUsage, DriveError> {
        let inner = self.inner.lock().unwrap();
        if inner.fail_pool {
            return Err(DriveError::Backend("mock pool failure".to_owned()));
        }
        Ok(inner.usage.clone())
    }

    fn allocate_thin_volume(&self, dev_id: u32) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.thin_volumes.contains_key(&dev_id) {
            return Err(DriveError::Backend(
                "mock thin volume id is already allocated".to_owned(),
            ));
        }
        inner
            .thin_volumes
            .insert(dev_id, format!("reserved-{dev_id}"));
        inner.events.push("allocate_thin_volume".to_owned());
        Ok(())
    }

    fn create_thin(&self, name: &str, dev_id: u32, sectors: u64) -> Result<(), DriveError> {
        {
            let mut gate = self.create_gate.state.lock().unwrap();
            gate.started = true;
            self.create_gate.wake.notify_all();
            while gate.blocked {
                gate = self.create_gate.wake.wait(gate).unwrap();
            }
        }
        let mut inner = self.inner.lock().unwrap();
        if sectors == 0 || name.is_empty() {
            return Err(DriveError::Backend("bad thin request".to_owned()));
        }
        if inner.thin_mappings.contains(name) {
            return Err(DriveError::Backend(
                "thin mapping already exists".to_owned(),
            ));
        }
        if !inner.thin_volumes.contains_key(&dev_id) {
            return Err(DriveError::Backend(
                "mock thin volume id is not allocated".to_owned(),
            ));
        }
        if let Some(store) = inner.probe_state.clone() {
            // Read the durable catalog through the manager's own RocksDB
            // handle: a second `open` of the same directory would block on
            // RocksDB's single-process lock. Pretty-printed rows keep the
            // assertions readable and preserve the original
            // persist-before-side-effect check.
            if let Ok(rows) = store.scan_prefix_blocking(b"v1/drive/".to_vec()) {
                let drives: Vec<serde_json::Value> = rows
                    .into_iter()
                    .filter_map(|(_, value)| serde_json::from_slice(&value).ok())
                    .collect();
                if let Ok(contents) =
                    serde_json::to_string_pretty(&serde_json::json!({ "drives": drives }))
                {
                    inner.probes.push(contents);
                }
            }
        }
        inner.thin_volumes.insert(dev_id, name.to_owned());
        inner.thin_mappings.insert(name.to_owned());
        inner.events.push("create_thin".to_owned());
        let mut gate = self.create_gate.state.lock().unwrap();
        gate.finished = true;
        self.create_gate.wake.notify_all();
        Ok(())
    }

    fn remove_thin(&self, name: &str) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        inner.thin_mappings.remove(name);
        inner.events.push("remove_thin".to_owned());
        Ok(())
    }

    fn delete_thin_volume(&self, dev_id: u32) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_delete {
            return Err(DriveError::Backend("mock delete failure".to_owned()));
        }
        if let Some(name) = inner.thin_volumes.remove(&dev_id) {
            inner.luks_headers.remove(&name);
            inner.luks_headers.remove(&format!("{name}-crypt"));
            inner.thin_mappings.remove(&name);
        }
        inner.events.push("delete_thin_volume".to_owned());
        Ok(())
    }
    fn thin_volume_exists(&self, dev_id: u32) -> Result<bool, DriveError> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .thin_volumes
            .contains_key(&dev_id))
    }

    fn thin_exists(&self, name: &str) -> Result<bool, DriveError> {
        Ok(self.inner.lock().unwrap().thin_mappings.contains(name))
    }

    fn mapper_exists(&self, name: &str) -> Result<bool, DriveError> {
        Ok(self.inner.lock().unwrap().mappers.contains_key(name))
    }

    fn format_luks(&self, device: &Path, key: &[u8], drive_id: &str) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_format {
            return Err(DriveError::Backend("mock format failure".to_owned()));
        }
        assert_eq!(key.len(), DRIVE_KEY_BYTES);
        assert!(device.starts_with("/dev/mapper"));
        let name = device.file_name().unwrap().to_str().unwrap().to_owned();
        inner.luks_headers.insert(name, drive_id.to_owned());
        inner.events.push("format_luks".to_owned());
        Ok(())
    }

    fn luks_uuid(&self, device: &Path) -> Result<Option<String>, DriveError> {
        let name = device.file_name().unwrap().to_str().unwrap().to_owned();
        Ok(self.inner.lock().unwrap().luks_headers.get(&name).cloned())
    }

    fn open_luks(
        &self,
        device: &Path,
        mapper: &str,
        key: &[u8],
        read_only: bool,
    ) -> Result<(), DriveError> {
        let device_name = device.file_name().unwrap().to_str().unwrap().to_owned();
        let drive_id = self
            .inner
            .lock()
            .unwrap()
            .luks_headers
            .get(&device_name)
            .cloned();
        if let Some(drive_id) = drive_id {
            let mut gate = self.open_gate.state.lock().unwrap();
            if gate.blocked_drive.as_deref() == Some(drive_id.as_str()) {
                gate.started = true;
                self.open_gate.wake.notify_all();
                while !gate.released {
                    gate = self.open_gate.wake.wait(gate).unwrap();
                }
            }
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_open {
            return Err(DriveError::Backend("mock open failure".to_owned()));
        }
        assert_eq!(key.len(), DRIVE_KEY_BYTES);
        let device = device_name;
        assert!(inner.thin_mappings.contains(&device));
        if inner.mappers.contains_key(mapper) {
            return Err(DriveError::Backend("mock mapper busy".to_owned()));
        }
        // Identity must be re-checked against the thin device, never a
        // mapper-name echo: inserting it here would mask a real regression
        // where production code queried the mapper's LUKS UUID instead of
        // the underlying thin device's.
        if !inner.luks_headers.contains_key(&device) {
            return Err(DriveError::Backend("mock LUKS header missing".to_owned()));
        }
        inner.mappers.insert(mapper.to_owned(), read_only);
        inner.events.push(format!("open_luks ro={read_only}"));
        Ok(())
    }

    fn close_luks(&self, mapper: &str) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_close && inner.mappers.contains_key(mapper) {
            return Err(DriveError::Backend("mock mapper busy".to_owned()));
        }
        inner.mappers.remove(mapper);
        inner.events.push("close_luks".to_owned());
        Ok(())
    }

    fn make_filesystem(
        &self,
        device: &Path,
        filesystem: DriveFilesystem,
    ) -> Result<(), DriveError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_mkfs {
            return Err(DriveError::Backend("mock mkfs failure".to_owned()));
        }
        let name = device.file_name().unwrap().to_str().unwrap().to_owned();
        let exists = inner.thin_mappings.contains(&name) || inner.mappers.contains_key(&name);
        assert!(exists, "mkfs target {name} does not exist");
        inner.events.push(format!("mkfs {}", filesystem.as_str()));
        Ok(())
    }

    fn thin_path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/dev/mapper/{name}"))
    }

    fn mapper_path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/dev/mapper/{name}"))
    }

    fn pool_binding(&self) -> Result<String, DriveError> {
        Ok(MOCK_POOL_BINDING.to_owned())
    }

    fn read_ledger(&self, binding: &str) -> Result<Option<u32>, DriveError> {
        if binding != MOCK_POOL_BINDING {
            return Err(DriveError::Backend(
                "mock ledger binding mismatch".to_owned(),
            ));
        }
        Ok(self.inner.lock().unwrap().ledger)
    }

    fn initialize_ledger(&self, binding: &str) -> Result<(), DriveError> {
        if binding != MOCK_POOL_BINDING {
            return Err(DriveError::Backend(
                "mock ledger binding mismatch".to_owned(),
            ));
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.ledger.is_none() {
            inner.ledger = Some(0);
        }
        Ok(())
    }

    fn write_ledger(&self, binding: &str, last_allocated: u32) -> Result<(), DriveError> {
        if binding != MOCK_POOL_BINDING {
            return Err(DriveError::Backend(
                "mock ledger binding mismatch".to_owned(),
            ));
        }
        let mut inner = self.inner.lock().unwrap();
        let current = inner
            .ledger
            .ok_or_else(|| DriveError::Backend("mock ledger is not initialized".to_owned()))?;
        inner.ledger = Some(current.max(last_allocated));
        Ok(())
    }
}

fn test_limits() -> DriveLimits {
    DriveLimits {
        max_size_mb: 4096,
        max_total_size_mb: 1024 * 1024,
        max_drives: 32,
        max_drives_per_sandbox: 8,
        data_usage_limit_percent: 90,
        metadata_usage_limit_percent: 80,
        metadata_reserve_blocks: 16,
        minimum_free_bytes: 0,
    }
}

fn test_manager(
    root: PathBuf,
    engine: MockEngine,
    limits: DriveLimits,
) -> (tempfile::TempDir, DriveManager) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join(root);
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let manager = DriveManager::open(root, engine, limits).unwrap();
    (directory, manager)
}

fn default_manager() -> (tempfile::TempDir, MockEngine, DriveManager) {
    let engine = MockEngine::healthy();
    let (directory, manager) = test_manager(PathBuf::from("drives"), engine.clone(), test_limits());
    (directory, engine, manager)
}

async fn create_drive(manager: &DriveManager, size_mb: u64, ephemeral: bool) -> DriveRecord {
    manager
        .create(DriveCreateRequest {
            size_mb,
            encrypted: true,
            filesystem: DriveFilesystem::Ext4,
            ephemeral,
        })
        .await
        .unwrap()
}

fn uuid(value: u128) -> String {
    Uuid::from_u128(value).hyphenated().to_string()
}

fn stored_record(id: &str, thin_id: u32, state: DriveState) -> StoredDrive {
    StoredDrive {
        id: id.to_owned(),
        size_mb: 64,
        encrypted: true,
        filesystem: DriveFilesystem::None,
        ephemeral: false,
        state,
        created_at: Utc::now(),
        sandbox_id: None,
        read_only: false,
        lease_id: None,
        status_message: None,
        thin_id,
        key: Some(DriveKeyEnvelope {
            algorithm: "AES-256-GCM".to_owned(),
            nonce: "AA".to_owned(),
            ciphertext: "AA".to_owned(),
        }),
        allocation_stage: AllocationStage::Formatted,
    }
}

async fn inject_record(manager: &DriveManager, record: StoredDrive) {
    let mut state = manager.inner.state.lock().await;
    state.drives.push(record);
    state::persist_blocking(&manager.inner.catalog, &state).unwrap();
}

#[tokio::test]
async fn create_persists_creating_before_device_side_effects() {
    let (_directory, engine, manager) = default_manager();
    engine.probe_state(manager.inner.catalog.clone());

    let record = create_drive(&manager, 64, false).await;
    assert_eq!(record.state, DriveState::Ready);
    assert_eq!(record.size_mb, 64);
    assert!(record.encrypted);
    assert_eq!(record.filesystem, DriveFilesystem::Ext4);
    assert_eq!(record.id, DriveId::parse(&record.id).unwrap().to_string());
    assert!(!engine.has_mapping(&format!(
        "aenv-drive-{}",
        Uuid::parse_str(&record.id).unwrap().simple()
    )));

    let probes = engine.probes();
    assert_eq!(probes.len(), 1);
    assert!(probes[0].contains("\"state\": \"creating\""));
    assert!(!probes[0].contains("\"state\": \"ready\""));

    let persisted = state::load_blocking(&manager.inner.catalog).unwrap();
    assert_eq!(persisted.drives.len(), 1);
    let envelope = persisted.drives[0].key.as_ref().unwrap();
    assert_eq!(envelope.algorithm, "AES-256-GCM");
    assert!(!probes[0].contains("plaintext"));
}

#[tokio::test]
async fn dropped_create_future_does_not_orphan_devices() {
    let (_directory, engine, manager) = default_manager();
    engine.block_create_thin();
    let create = tokio::spawn({
        let manager = manager.clone();
        async move {
            manager
                .create(DriveCreateRequest {
                    size_mb: 64,
                    ..DriveCreateRequest::default()
                })
                .await
        }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::task::spawn_blocking({
            let engine = engine.clone();
            move || engine.wait_create_started()
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let creating = manager.list().await.unwrap();
    assert_eq!(creating.len(), 1);
    let drive_id = creating[0].id.clone();
    assert_eq!(creating[0].state, DriveState::Creating);

    create.abort();
    let _ = create.await;

    let delete = manager.delete(&drive_id).await;
    assert!(matches!(delete, Err(DriveError::Conflict(_))));
    let report = manager.reconcile().await.unwrap();
    assert!(!report.repaired.contains(&drive_id));
    assert_eq!(
        manager.get(&drive_id).await.unwrap().state,
        DriveState::Creating
    );

    engine.release_create_thin();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::task::spawn_blocking({
            let engine = engine.clone();
            move || engine.wait_create_finished()
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let drives = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let drives = manager.list().await.unwrap();
            if drives
                .iter()
                .all(|drive| drive.state != DriveState::Creating)
            {
                break drives;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(drives.is_empty() || drives.len() == 1);
    let catalog_ids: HashSet<u32> = state::load_blocking(&manager.inner.catalog)
        .unwrap()
        .drives
        .iter()
        .map(|drive| drive.thin_id)
        .collect();
    assert_eq!(engine.volume_ids(), catalog_ids);
}

#[tokio::test]
async fn create_rejects_invalid_requests_and_plaintext_by_default() {
    let (_directory, _engine, manager) = default_manager();
    let zero = manager
        .create(DriveCreateRequest {
            size_mb: 0,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(zero, Err(DriveError::Invalid(_))));

    let oversize = manager
        .create(DriveCreateRequest {
            size_mb: 4097,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(oversize, Err(DriveError::Invalid(_))));

    let plaintext = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            encrypted: false,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(plaintext, Err(DriveError::Invalid(_))));
}

#[tokio::test]
async fn create_enforces_count_total_size_and_sandbox_quotas() {
    let mut limits = test_limits();
    limits.max_drives = 1;
    limits.max_drives_per_sandbox = 1;
    let (_directory, manager) = test_manager(PathBuf::from("count"), MockEngine::healthy(), limits);
    create_drive(&manager, 64, false).await;
    let second = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(second, Err(DriveError::Conflict(_))));

    let mut limits = test_limits();
    limits.max_total_size_mb = 64;
    let (_directory, manager) = test_manager(PathBuf::from("total"), MockEngine::healthy(), limits);
    create_drive(&manager, 64, false).await;
    let over_total = manager
        .create(DriveCreateRequest {
            size_mb: 32,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(over_total, Err(DriveError::Conflict(_))));

    let mut limits = test_limits();
    limits.max_drives_per_sandbox = 2;
    let (_directory, manager) =
        test_manager(PathBuf::from("per-sandbox"), MockEngine::healthy(), limits);
    let first = create_drive(&manager, 32, false).await;
    let second = create_drive(&manager, 32, false).await;
    let third = create_drive(&manager, 32, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    manager.reserve(&first.id, sandbox, false).await.unwrap();
    manager.reserve(&second.id, sandbox, false).await.unwrap();
    let rejected = manager.reserve(&third.id, sandbox, false).await;
    assert!(matches!(rejected, Err(DriveError::Conflict(_))));
}

#[tokio::test]
async fn create_enforces_thin_data_and_metadata_admission() {
    let engine = MockEngine::healthy();
    engine.set_usage(PoolUsage {
        data_used_blocks: 0,
        data_total_blocks: 1000,
        data_block_size_bytes: 65_536,
        metadata_used_blocks: 0,
        metadata_total_blocks: 10_000,
        needs_check: false,
    });
    let (_directory, manager) = test_manager(PathBuf::from("data"), engine.clone(), test_limits());
    let data_full = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(data_full, Err(DriveError::Conflict(_))));

    engine.set_usage(PoolUsage {
        data_used_blocks: 0,
        data_total_blocks: 100_000,
        data_block_size_bytes: 65_536,
        metadata_used_blocks: 900,
        metadata_total_blocks: 1000,
        needs_check: false,
    });
    let metadata_full = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(metadata_full, Err(DriveError::Conflict(_))));

    engine.set_usage(PoolUsage {
        data_used_blocks: 0,
        data_total_blocks: 100_000,
        data_block_size_bytes: 65_536,
        metadata_used_blocks: 0,
        metadata_total_blocks: 10_000,
        needs_check: true,
    });
    let needs_check = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(needs_check, Err(DriveError::Conflict(_))));
}

#[tokio::test]
async fn create_provisioning_failure_rolls_back_catalog_and_devices() {
    let (_directory, engine, manager) = default_manager();
    engine.set_fail_format(true);
    engine.probe_state(manager.inner.catalog.clone());

    let result = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert!(manager.list().await.unwrap().is_empty());
    assert_eq!(engine.volume_count(), 0);
    assert!(!engine.events().iter().any(|event| event == "mkfs ext4"));
    assert!(engine.probes()[0].contains("\"state\": \"creating\""));
}

#[tokio::test]
async fn failed_cleanup_marks_drive_failed_and_delete_retries() {
    let (_directory, engine, manager) = default_manager();
    engine.set_fail_mkfs(true);
    engine.set_fail_delete(true);

    let result = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            ..DriveCreateRequest::default()
        })
        .await;
    assert!(matches!(result, Err(DriveError::Backend(_))));
    let drives = manager.list().await.unwrap();
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].state, DriveState::Failed);
    assert_eq!(engine.volume_count(), 1);

    engine.set_fail_delete(false);
    manager.delete(&drives[0].id).await.unwrap();
    assert!(manager.list().await.unwrap().is_empty());
    assert_eq!(engine.volume_count(), 0);
}

#[tokio::test]
async fn reserve_is_exclusive_idempotent_and_read_only_aware() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let other = "22222222-2222-7222-8222-222222222222";

    let lease = manager.reserve(&drive.id, sandbox, true).await.unwrap();
    assert!(lease.read_only);
    assert!(lease.encrypted);
    assert_eq!(
        lease.backing_path,
        engine.mapper_path(&format!(
            "aenv-drive-{}-crypt",
            Uuid::parse_str(&drive.id).unwrap().simple()
        ))
    );
    assert_eq!(
        engine.mapper_read_only(lease.backing_path.file_name().unwrap().to_str().unwrap()),
        Some(true)
    );

    let same = manager.reserve(&drive.id, sandbox, true).await.unwrap();
    assert_eq!(same.backing_path, lease.backing_path);
    assert_eq!(same.lease_id, lease.lease_id);

    let flipped = manager.reserve(&drive.id, sandbox, false).await;
    assert!(matches!(flipped, Err(DriveError::Conflict(_))));
    let foreign = manager.reserve(&drive.id, other, true).await;
    assert!(matches!(foreign, Err(DriveError::Conflict(_))));
}

#[tokio::test]
async fn activate_and_release_preserve_pause_and_detach() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let lease = manager.reserve(&drive.id, sandbox, false).await.unwrap();
    let attached = manager.activate(&drive.id, sandbox).await.unwrap();
    assert_eq!(attached.state, DriveState::Attached);
    assert_eq!(attached.sandbox_id.as_deref(), Some(sandbox));
    assert_eq!(
        manager.activate(&drive.id, sandbox).await.unwrap().state,
        DriveState::Attached
    );
    // Pause makes no backend call: the reservation is retained.
    let leased = manager.list().await.unwrap();
    assert_eq!(leased[0].state, DriveState::Attached);
    assert_eq!(leased[0].lease_id.as_deref(), Some(lease.lease_id.as_str()));

    let released = manager.release(sandbox).await.unwrap();
    assert_eq!(released.len(), 1);
    assert!(engine
        .mapper_read_only(lease.backing_path.file_name().unwrap().to_str().unwrap())
        .is_none());
    let ready = manager.get(&drive.id).await.unwrap();
    assert_eq!(ready.state, DriveState::Ready);
    assert!(ready.sandbox_id.is_none());

    assert!(manager.release(sandbox).await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_detach_keeps_ownership_for_retry() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let lease = manager.reserve(&drive.id, sandbox, false).await.unwrap();
    manager.activate(&drive.id, sandbox).await.unwrap();
    let mapper = lease
        .backing_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    engine.set_fail_close(true);
    let failed = manager.release(sandbox).await;
    assert!(matches!(failed, Err(DriveError::Backend(_))));
    let still_owned = manager.get(&drive.id).await.unwrap();
    assert_eq!(still_owned.state, DriveState::Attached);
    assert_eq!(still_owned.sandbox_id.as_deref(), Some(sandbox));
    assert!(engine.has_mapper(&mapper));
    let foreign = manager
        .reserve(&drive.id, "22222222-2222-7222-8222-222222222222", false)
        .await;
    assert!(matches!(foreign, Err(DriveError::Conflict(_))));

    engine.set_fail_close(false);
    manager.release(sandbox).await.unwrap();
    assert_eq!(
        manager.get(&drive.id).await.unwrap().state,
        DriveState::Ready
    );
}

#[tokio::test]
async fn release_deletes_ephemeral_drives_and_keeps_persistent_drives() {
    let (_directory, engine, manager) = default_manager();
    let persistent = create_drive(&manager, 64, false).await;
    let ephemeral = create_drive(&manager, 64, true).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    manager
        .reserve(&persistent.id, sandbox, false)
        .await
        .unwrap();
    manager
        .reserve(&ephemeral.id, sandbox, false)
        .await
        .unwrap();

    let released = manager.release(sandbox).await.unwrap();
    assert_eq!(released.len(), 2);
    assert_eq!(
        manager.get(&persistent.id).await.unwrap().state,
        DriveState::Ready
    );
    assert!(matches!(
        manager.get(&ephemeral.id).await,
        Err(DriveError::NotFound(_))
    ));
    assert_eq!(engine.volume_count(), 1);
}

#[tokio::test]
async fn release_one_and_rollback_are_idempotent_and_lease_checked() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let lease = manager.reserve(&drive.id, sandbox, false).await.unwrap();
    manager.release_one(&drive.id, sandbox).await.unwrap();
    manager.release_one(&drive.id, sandbox).await.unwrap();
    assert_eq!(
        manager.get(&drive.id).await.unwrap().state,
        DriveState::Ready
    );

    let fresh = manager.reserve(&drive.id, sandbox, false).await.unwrap();
    manager.rollback(&lease).await.unwrap_err();
    // The old lease must not release the new reservation.
    assert_eq!(
        manager.get(&drive.id).await.unwrap().state,
        DriveState::Reserved
    );
    assert!(engine
        .mapper_read_only(fresh.backing_path.file_name().unwrap().to_str().unwrap())
        .is_some());
    manager.rollback(&fresh).await.unwrap();
    assert_eq!(
        manager.get(&drive.id).await.unwrap().state,
        DriveState::Ready
    );
}

#[tokio::test]
async fn rollback_deletes_ephemeral_reservations() {
    let (_directory, _engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, true).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let lease = manager.reserve(&drive.id, sandbox, false).await.unwrap();
    manager.rollback(&lease).await.unwrap();
    assert!(matches!(
        manager.get(&drive.id).await,
        Err(DriveError::NotFound(_))
    ));
}

#[tokio::test]
async fn delete_conflicts_while_attached_and_retries_deleting_records() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    manager.reserve(&drive.id, sandbox, false).await.unwrap();
    let conflict = manager.delete(&drive.id).await;
    assert!(matches!(conflict, Err(DriveError::Conflict(_))));
    manager.release(sandbox).await.unwrap();
    manager.delete(&drive.id).await.unwrap();
    assert!(matches!(
        manager.get(&drive.id).await,
        Err(DriveError::NotFound(_))
    ));

    let id = uuid(7);
    let deleting = stored_record(&id, 77, DriveState::Deleting);
    engine.add_inactive_luks_volume(deleting.thin_name().unwrap(), deleting.thin_id, id.clone());
    inject_record(&manager, deleting).await;
    manager.delete(&id).await.unwrap();
    assert!(matches!(
        manager.get(&id).await,
        Err(DriveError::NotFound(_))
    ));
}

#[tokio::test]
async fn delete_is_idempotent_after_logical_volume_was_already_removed() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let record = state::load_blocking(&manager.inner.catalog).unwrap().drives[0].clone();
    engine.delete_thin_volume(record.thin_id).unwrap();

    manager.delete(&drive.id).await.unwrap();
    assert!(matches!(
        manager.get(&drive.id).await,
        Err(DriveError::NotFound(_))
    ));
}

#[tokio::test]
async fn reconcile_removes_creating_row_without_an_allocated_volume() {
    // Crash window: before `allocate_thin_volume` ever ran (or it never
    // reached `Ok`), so the engine has no trace of this id at all.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(35);
    let mut record = stored_record(&id, 11, DriveState::Creating);
    record.allocation_stage = AllocationStage::Intent;
    inject_record(&manager, record).await;

    let report = manager.reconcile().await.unwrap();
    assert!(report.repaired.contains(&id));
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(11));
}

#[tokio::test]
async fn delete_removes_a_creating_row_crashed_before_allocation() {
    // Same crash window as above, exercised through DELETE instead of
    // reconcile.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(36);
    let mut record = stored_record(&id, 12, DriveState::Creating);
    record.allocation_stage = AllocationStage::Intent;
    inject_record(&manager, record).await;

    manager.delete(&id).await.unwrap();
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(12));
}

#[tokio::test]
async fn reconcile_rolls_back_creating_and_keeps_unknown_live_reservations() {
    let (_directory, engine, manager) = default_manager();
    let creating = uuid(8);
    let deleting = uuid(9);
    let creating_record = stored_record(&creating, 101, DriveState::Creating);
    let deleting_record = stored_record(&deleting, 102, DriveState::Deleting);
    engine.add_inactive_luks_volume(
        creating_record.thin_name().unwrap(),
        creating_record.thin_id,
        creating.clone(),
    );
    engine.add_inactive_luks_volume(
        deleting_record.thin_name().unwrap(),
        deleting_record.thin_id,
        deleting.clone(),
    );
    inject_record(&manager, creating_record).await;
    inject_record(&manager, deleting_record).await;

    let live = create_drive(&manager, 64, false).await;
    let sandbox = "11111111-1111-7111-8111-111111111111";
    manager.reserve(&live.id, sandbox, false).await.unwrap();
    manager.activate(&live.id, sandbox).await.unwrap();

    engine.clear_devices();
    let report = manager.reconcile().await.unwrap();
    assert!(report.repaired.contains(&creating));
    assert!(report.repaired.contains(&deleting));
    assert!(manager.get(&creating).await.is_err());
    assert!(manager.get(&deleting).await.is_err());

    let attached = manager.get(&live.id).await.unwrap();
    assert_eq!(attached.state, DriveState::Attached);
    assert_eq!(attached.sandbox_id.as_deref(), Some(sandbox));
    assert!(engine
        .mapper_read_only(&format!(
            "aenv-drive-{}-crypt",
            Uuid::parse_str(&live.id).unwrap().simple()
        ))
        .is_some());
}

#[tokio::test]
async fn owner_reconcile_releases_only_absent_owners() {
    let (_directory, _engine, manager) = default_manager();
    let persistent = create_drive(&manager, 64, false).await;
    let ephemeral = create_drive(&manager, 64, true).await;
    let sandbox = "11111111-1111-7111-8111-111111111111".to_owned();
    manager
        .reserve(&persistent.id, &sandbox, false)
        .await
        .unwrap();
    manager
        .reserve(&ephemeral.id, &sandbox, false)
        .await
        .unwrap();
    manager.activate(&persistent.id, &sandbox).await.unwrap();
    manager.activate(&ephemeral.id, &sandbox).await.unwrap();

    let mut keep = HashSet::new();
    keep.insert(sandbox.clone());
    let report = manager.reconcile_owners(&keep).await.unwrap();
    assert!(report.repaired.is_empty());
    assert_eq!(
        manager.get(&persistent.id).await.unwrap().state,
        DriveState::Attached
    );

    let report = manager.reconcile_owners(&HashSet::new()).await.unwrap();
    assert_eq!(report.repaired.len(), 2);
    assert_eq!(
        manager.get(&persistent.id).await.unwrap().state,
        DriveState::Ready
    );
    assert!(matches!(
        manager.get(&ephemeral.id).await,
        Err(DriveError::NotFound(_))
    ));
}

#[tokio::test]
async fn missing_encrypted_backing_is_not_recreated_on_attach() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let (thin_id, thin_name) = {
        let state = state::load_blocking(&manager.inner.catalog).unwrap();
        (
            state.drives[0].thin_id,
            state.drives[0].thin_name().unwrap(),
        )
    };
    engine.delete_thin_volume(thin_id).unwrap();

    let sandbox = "11111111-1111-7111-8111-111111111111";
    let result = manager.reserve(&drive.id, sandbox, false).await;
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert_eq!(
        manager.get(&drive.id).await.unwrap().state,
        DriveState::Ready
    );
    assert!(!engine.has_mapper(&format!("{thin_name}-crypt")));
    let report = manager.reconcile().await.unwrap();
    assert!(report
        .failed
        .iter()
        .any(|failure| failure.drive_id == drive.id));
    assert!(manager
        .get(&drive.id)
        .await
        .ok()
        .is_some_and(|record| { record.state == DriveState::Failed }));
}

#[test]
fn open_failure_never_deletes_an_unverified_thin_volume() {
    let engine = MockEngine::healthy();
    let record = stored_record(&uuid(31), 7, DriveState::Ready);
    let thin_name = record.thin_name().unwrap();
    engine.add_inactive_blank_volume(thin_name.clone(), record.thin_id);
    let observer = engine.clone();
    let key = Zeroizing::new(vec![0; DRIVE_KEY_BYTES]);
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::open_blocking(engine.as_ref(), &record, Some(&key), false);
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert!(observer.has_volume(record.thin_id));
    assert!(!observer.has_mapping(&thin_name));
    assert!(observer
        .events()
        .iter()
        .all(|event| event != "delete_thin_volume"));
}

#[test]
fn deprovision_failure_never_deletes_an_unverified_thin_volume() {
    let engine = MockEngine::healthy();
    let mut record = stored_record(&uuid(32), 8, DriveState::Deleting);
    // No marker: even though the ledger covers this id, a `None` stage
    // alone must never authorize a numeric delete of a headerless volume.
    record.allocation_stage = AllocationStage::None;
    engine.set_ledger(Some(record.thin_id));
    let thin_name = record.thin_name().unwrap();
    engine.add_inactive_blank_volume(thin_name, record.thin_id);
    let observer = engine.clone();
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::deprovision_blocking(engine.as_ref(), &record, MOCK_POOL_BINDING);
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert!(observer.has_volume(record.thin_id));
    assert!(observer
        .events()
        .iter()
        .all(|event| event != "delete_thin_volume"));
}

#[tokio::test]
async fn reconcile_deletes_a_blank_volume_crashed_after_allocation() {
    // Crash window: `allocate_thin_volume` returned `Ok` (the ledger
    // already covers this id and the `Allocated` marker was persisted) but
    // the process died before `format_luks` ran, leaving a blank thin
    // volume that deprovision must now be able to recover.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(37);
    let mut record = stored_record(&id, 13, DriveState::Creating);
    record.allocation_stage = AllocationStage::Allocated;
    engine.set_ledger(Some(13));
    engine.add_inactive_blank_volume(record.thin_name().unwrap(), 13);
    inject_record(&manager, record).await;

    assert!(engine.has_volume(13));
    let report = manager.reconcile().await.unwrap();
    assert!(report.repaired.contains(&id));
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(13));
    assert!(engine
        .events()
        .iter()
        .any(|event| event == "delete_thin_volume"));
}

#[tokio::test]
async fn delete_deletes_a_blank_volume_crashed_after_allocation() {
    // Same crash window as above, but the row already landed in `Failed`
    // (as a prior reconcile attempt without this recovery path would leave
    // it) and the volume is recovered via DELETE instead of reconcile.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(38);
    let mut record = stored_record(&id, 14, DriveState::Failed);
    record.allocation_stage = AllocationStage::Intent;
    record.status_message = Some("simulated crash".to_owned());
    engine.set_ledger(Some(14));
    engine.add_inactive_blank_volume(record.thin_name().unwrap(), 14);
    inject_record(&manager, record).await;

    manager.delete(&id).await.unwrap();
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(14));
}

#[test]
fn deprovision_refuses_a_blank_volume_whose_thin_id_exceeds_the_ledger() {
    // Defensive: a marker alone is not sufficient if the id sits above
    // anything our ledger ever issued. That combination can never happen
    // through one of our own crash windows, so it must still be treated as
    // foreign.
    let engine = MockEngine::healthy();
    let mut record = stored_record(&uuid(39), 15, DriveState::Creating);
    record.allocation_stage = AllocationStage::Allocated;
    engine.set_ledger(Some(10));
    engine.add_inactive_blank_volume(record.thin_name().unwrap(), 15);
    let observer = engine.clone();
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::deprovision_blocking(engine.as_ref(), &record, MOCK_POOL_BINDING);
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert!(observer.has_volume(15));
}

#[tokio::test]
async fn reconcile_deletes_a_volume_crashed_after_format_before_filesystem() {
    // Crash window: `format_luks` returned `Ok` (the `Formatted` marker was
    // persisted and the LUKS header now exists on the still-mapped thin
    // device) but the process died before `open_luks`/`make_filesystem`
    // ran. The header is already sufficient proof of ownership; the marker
    // does not need to add a numeric fallback for this window.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(40);
    let mut record = stored_record(&id, 16, DriveState::Creating);
    record.allocation_stage = AllocationStage::Formatted;
    engine.set_ledger(Some(16));
    let thin_name = record.thin_name().unwrap();
    engine.add_mapping(thin_name.clone(), 16);
    engine.set_luks_header(thin_name, id.clone());
    inject_record(&manager, record).await;

    let report = manager.reconcile().await.unwrap();
    assert!(report.repaired.contains(&id));
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(16));
}

#[tokio::test]
async fn delete_detaches_and_deletes_a_volume_crashed_after_filesystem_before_ready() {
    // Crash window: `make_filesystem` ran but the process died before
    // `close_luks`/`remove_thin` finished and before the catalog row was
    // published `Ready`, so the LUKS mapper is still open. DELETE must
    // close it (detach-before-ready) before removing the thin volume.
    let (_directory, engine, manager) = default_manager();
    let id = uuid(41);
    let mut record = stored_record(&id, 17, DriveState::Failed);
    record.allocation_stage = AllocationStage::Formatted;
    record.status_message = Some("simulated crash".to_owned());
    engine.set_ledger(Some(17));
    let thin_name = record.thin_name().unwrap();
    let mapper_name = record.mapper_name().unwrap();
    engine.add_mapping(thin_name.clone(), 17);
    engine.set_luks_header(thin_name, id.clone());
    engine.mark_mapper_open(mapper_name.clone(), false);
    inject_record(&manager, record).await;

    manager.delete(&id).await.unwrap();
    assert!(manager.get(&id).await.is_err());
    assert!(!engine.has_volume(17));
    assert!(!engine.has_mapper(&mapper_name));
}

#[tokio::test]
async fn reconcile_failure_never_deletes_an_unverified_thin_volume() {
    let (_directory, engine, manager) = default_manager();
    let _drive = create_drive(&manager, 64, false).await;
    let record = {
        let state = state::load_blocking(&manager.inner.catalog).unwrap();
        state.drives[0].clone()
    };
    engine.delete_thin_volume(record.thin_id).unwrap();
    let events_before = engine.events().len();
    engine.add_inactive_blank_volume(record.thin_name().unwrap(), record.thin_id);

    let report = manager.reconcile().await.unwrap();
    assert!(report
        .failed
        .iter()
        .any(|failure| failure.drive_id == record.id));
    assert_eq!(
        manager.get(&record.id).await.unwrap().state,
        DriveState::Failed
    );
    assert!(engine.has_volume(record.thin_id));
    assert!(engine.events()[events_before..]
        .iter()
        .all(|event| event != "delete_thin_volume"));
}

#[tokio::test]
async fn stale_catalog_advances_past_the_in_pool_ledger() {
    let engine = MockEngine::healthy();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("drives");
    let manager =
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()).unwrap();
    let first = create_drive(&manager, 64, false).await;
    let second = create_drive(&manager, 64, false).await;
    assert_eq!(engine.ledger(), Some(2));
    // Restore a stale catalog: drop the second row and rewind the allocator
    // counter, exactly as copying an older catalog backup would. The store is
    // reopened after the manager closed so RocksDB's process lock is free.
    drop(manager);
    {
        let store = state::open_catalog_blocking(&state::catalog_path(&root)).unwrap();
        state::delete_row_blocking(&store, &second.id).unwrap();
        state::put_next_thin_id_blocking(&store, 1).unwrap();
    }

    let manager = DriveManager::open(root, Arc::new(engine.clone()), test_limits()).unwrap();
    assert_eq!(manager.inner.state.lock().await.next_thin_id, 3);
    let third = create_drive(&manager, 64, false).await;
    let state = state::load_blocking(&manager.inner.catalog).unwrap();
    let third_record = state
        .drives
        .iter()
        .find(|drive| drive.id == third.id)
        .unwrap();
    assert_eq!(third_record.thin_id, 3);
    assert!(engine.has_volume(2), "newer drive volume must survive");
    assert_ne!(first.id, second.id);
}

#[test]
fn formatting_refuses_an_inactive_foreign_luks_volume() {
    let engine = MockEngine::healthy();
    let record = stored_record(&uuid(21), 7, DriveState::Creating);
    let name = record.thin_name().unwrap();
    engine.add_inactive_luks_volume(name, 7, uuid(999));
    let observer = engine.clone();
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::provision_blocking(engine, record, None, None, &|_| Ok(()));
    assert!(matches!(
        result,
        Err(ProvisionFailure {
            cleanup_ok: true,
            ..
        })
    ));
    assert!(observer.has_volume(7));
    assert!(observer
        .events()
        .iter()
        .all(|event| event != "delete_thin_volume" && event != "format_luks"));
}

#[test]
fn provisioning_refuses_an_inactive_blank_foreign_volume() {
    let engine = MockEngine::healthy();
    let record = stored_record(&uuid(34), 10, DriveState::Creating);
    let thin_name = record.thin_name().unwrap();
    engine.add_inactive_blank_volume(thin_name, record.thin_id);
    let observer = engine.clone();
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::provision_blocking(engine, record, None, None, &|_| Ok(()));
    assert!(matches!(
        result,
        Err(ProvisionFailure {
            cleanup_ok: true,
            ..
        })
    ));
    assert!(observer.has_volume(10));
    assert!(observer
        .events()
        .iter()
        .all(|event| event != "delete_thin_volume" && event != "format_luks"));
}

#[tokio::test]
async fn delete_refuses_a_volume_with_foreign_luks_identity() {
    let (_directory, engine, manager) = default_manager();
    create_drive(&manager, 64, false).await;
    let record = {
        let state = state::load_blocking(&manager.inner.catalog).unwrap();
        state.drives[0].clone()
    };
    let thin_name = record.thin_name().unwrap();
    engine.set_luks_header(thin_name, uuid(777));
    let engine_arc: Arc<dyn DriveEngine> = Arc::new(engine.clone());
    let result = super::deprovision_blocking(engine_arc.as_ref(), &record, MOCK_POOL_BINDING);
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert!(engine.has_volume(record.thin_id));
}

#[tokio::test]
async fn reconcile_reports_ephemeral_orphans_without_deleting_them() {
    let (_directory, engine, manager) = default_manager();
    let ephemeral = create_drive(&manager, 64, true).await;
    let report = manager.reconcile().await.unwrap();
    assert_eq!(report.orphaned_ephemeral, vec![ephemeral.id.clone()]);
    assert!(manager.get(&ephemeral.id).await.is_ok());
    assert_eq!(engine.volume_count(), 1);
}

#[tokio::test]
async fn unencrypted_drive_creation_is_rejected() {
    let engine = MockEngine::healthy();
    let (_directory, manager) = test_manager(PathBuf::from("plain"), engine.clone(), test_limits());
    let result = manager
        .create(DriveCreateRequest {
            size_mb: 64,
            encrypted: false,
            filesystem: DriveFilesystem::None,
            ephemeral: false,
        })
        .await;
    assert!(matches!(result, Err(DriveError::Invalid(_))));
    assert!(engine.events().is_empty());
    assert!(manager.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn master_key_is_preserved_and_required_for_existing_drives() {
    let engine = MockEngine::healthy();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("drives");
    let manager =
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()).unwrap();
    let drive = create_drive(&manager, 64, false).await;
    let key_path = root.join("secrets").join("master.key");
    let before = std::fs::read_to_string(&key_path).unwrap();
    drop(manager);

    let reopened =
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()).unwrap();
    assert_eq!(std::fs::read_to_string(&key_path).unwrap(), before);
    let sandbox = "11111111-1111-7111-8111-111111111111";
    reopened.reserve(&drive.id, sandbox, false).await.unwrap();
    drop(reopened);

    std::fs::remove_file(&key_path).unwrap();
    let missing = DriveManager::open(root.clone(), Arc::new(engine), test_limits());
    assert!(matches!(missing, Err(DriveError::Backend(_))));
    assert!(!key_path.exists());
}

#[tokio::test]
async fn missing_catalog_with_an_existing_master_key_fails_closed() {
    let (_directory, engine, manager) = default_manager();
    create_drive(&manager, 64, false).await;
    let root = manager.inner.root.clone();
    let key_path = root.join("secrets").join("master.key");
    drop(manager);
    std::fs::remove_dir_all(state::catalog_path(&root)).unwrap();
    let reopened = DriveManager::open(root, Arc::new(engine), test_limits());
    assert!(matches!(reopened, Err(DriveError::Backend(_))));
    assert!(key_path.exists());
}

#[tokio::test]
async fn catalog_loss_without_master_key_still_fails_closed() {
    let (_directory, engine, manager) = default_manager();
    create_drive(&manager, 64, false).await;
    let root = manager.inner.root.clone();
    let key_path = root.join("secrets").join("master.key");
    let identity_path = state::identity_path(&root);
    drop(manager);
    std::fs::remove_dir_all(state::catalog_path(&root)).unwrap();
    std::fs::remove_file(&key_path).unwrap();
    assert!(identity_path.exists());
    assert!(matches!(
        DriveManager::open(root, Arc::new(engine), test_limits()),
        Err(DriveError::Backend(_))
    ));
    assert!(!key_path.exists());
}

#[tokio::test]
async fn corrupt_key_envelope_fails_reservation_closed() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    // Corrupt the durable row through the manager's own store, then reopen:
    // the manager must load it but refuse to unwrap the wrapped key.
    {
        let mut state = manager.inner.state.lock().await;
        state.drives[0].key.as_mut().unwrap().ciphertext = "A".repeat(64);
        state::persist_blocking(&manager.inner.catalog, &state).unwrap();
    }
    let root = manager.inner.root.clone();
    drop(manager);

    let reopened = DriveManager::open(root, Arc::new(engine.clone()), test_limits()).unwrap();
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let result = reopened.reserve(&drive.id, sandbox, false).await;
    assert!(matches!(result, Err(DriveError::Backend(_))));
    assert_eq!(
        reopened.get(&drive.id).await.unwrap().state,
        DriveState::Ready
    );
    assert!(!engine.has_mapper(&format!(
        "aenv-drive-{}-crypt",
        Uuid::parse_str(&drive.id).unwrap().simple()
    )));
}

#[tokio::test]
async fn pool_identity_mismatch_fails_closed() {
    let (_directory, engine, manager) = default_manager();
    create_drive(&manager, 64, false).await;
    let root = manager.inner.root.clone();
    let identity = state::identity_path(&root);
    drop(manager);
    std::fs::write(&identity, b"name:other-pool\nuuid:other").unwrap();
    assert!(matches!(
        DriveManager::open(root, Arc::new(engine), test_limits()),
        Err(DriveError::Backend(_))
    ));
}

#[tokio::test]
async fn corrupt_catalog_and_catalog_symlink_fail_closed() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let root = manager.inner.root.clone();
    let catalog_dir = state::catalog_path(&root);
    drop(manager);
    {
        let store = state::open_catalog_blocking(&catalog_dir).unwrap();
        store
            .write_batch_blocking([LocalKvBatchOp::put(
                state::drive_row_key(&drive.id),
                b"not a row".to_vec(),
            )])
            .unwrap();
    }
    assert!(matches!(
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()),
        Err(DriveError::Backend(_))
    ));

    #[cfg(unix)]
    {
        // A symlinked catalog directory must be rejected the same way a
        // symlinked state file was: the identity set may not be redirected.
        let target = root.join("catalog-copy.db");
        std::fs::create_dir(&target).unwrap();
        std::fs::remove_dir_all(&catalog_dir).unwrap();
        std::os::unix::fs::symlink(&target, &catalog_dir).unwrap();
        assert!(matches!(
            DriveManager::open(root, Arc::new(engine), test_limits()),
            Err(DriveError::Backend(_))
        ));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn master_key_symlink_and_wrong_mode_are_rejected() {
    use std::os::unix::fs::PermissionsExt;

    let engine = MockEngine::healthy();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("drives");
    let manager =
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()).unwrap();
    create_drive(&manager, 64, false).await;
    drop(manager);
    let key_path = root.join("secrets").join("master.key");
    let saved = std::fs::read(&key_path).unwrap();
    let target = root.join("secrets").join("master-copy");
    std::fs::write(&target, &saved).unwrap();
    std::fs::remove_file(&key_path).unwrap();
    std::os::unix::fs::symlink(&target, &key_path).unwrap();
    assert!(matches!(
        DriveManager::open(root.clone(), Arc::new(engine.clone()), test_limits()),
        Err(DriveError::Backend(_))
    ));

    std::fs::remove_file(&key_path).unwrap();
    std::fs::write(&key_path, &saved).unwrap();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        DriveManager::open(root, Arc::new(engine), test_limits()),
        Err(DriveError::Backend(_))
    ));
}

#[tokio::test]
async fn concurrent_reservations_have_exactly_one_winner() {
    let (_directory, _engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    let first = manager.clone();
    let second = manager.clone();
    let id_first = drive.id.clone();
    let id_second = drive.id.clone();
    let (left, right) = tokio::join!(
        async move {
            first
                .reserve(&id_first, "11111111-1111-7111-8111-111111111111", false)
                .await
        },
        async move {
            second
                .reserve(&id_second, "22222222-2222-7222-8222-222222222222", false)
                .await
        }
    );
    assert!(
        matches!((&left, &right), (Ok(_), Err(DriveError::Conflict(_))))
            || matches!((&left, &right), (Err(DriveError::Conflict(_)), Ok(_)))
    );
}

#[tokio::test]
async fn blocked_reservation_does_not_stall_an_unrelated_drive() {
    let (_directory, engine, manager) = default_manager();
    let drive_a = create_drive(&manager, 64, false).await;
    let drive_b = create_drive(&manager, 64, false).await;
    engine.block_open_for(&drive_a.id);

    let reserve_a = tokio::spawn({
        let manager = manager.clone();
        let drive_id = drive_a.id.clone();
        async move {
            manager
                .reserve(&drive_id, "11111111-1111-7111-8111-111111111111", false)
                .await
        }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::task::spawn_blocking({
            let engine = engine.clone();
            move || engine.wait_open_started()
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let lease_b = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        manager.reserve(&drive_b.id, "22222222-2222-7222-8222-222222222222", false),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        manager.get(&drive_b.id).await.unwrap().state,
        DriveState::Reserved
    );
    manager.rollback(&lease_b).await.unwrap();

    engine.release_open();
    let lease_a = tokio::time::timeout(std::time::Duration::from_secs(1), reserve_a)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        manager.get(&drive_a.id).await.unwrap().state,
        DriveState::Reserved
    );
    manager.rollback(&lease_a).await.unwrap();
    assert_eq!(
        manager.get(&drive_a.id).await.unwrap().state,
        DriveState::Ready
    );
}

#[tokio::test]
async fn list_get_delete_round_trip() {
    let (_directory, engine, manager) = default_manager();
    let first = create_drive(&manager, 32, false).await;
    let second = create_drive(&manager, 64, true).await;
    let listed = manager.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(manager.get(&first.id).await.unwrap().id, first.id);
    manager.delete(&first.id).await.unwrap();
    assert!(matches!(
        manager.get(&first.id).await,
        Err(DriveError::NotFound(_))
    ));
    assert!(manager.get(&second.id).await.is_ok());
    assert_eq!(engine.volume_count(), 1);
}

#[test]
fn provisioning_refuses_to_format_an_existing_thin_device() {
    let engine = MockEngine::healthy();
    let record = stored_record(&uuid(12), 7, DriveState::Creating);
    let thin_name = record.thin_name().unwrap();
    engine.add_mapping(thin_name, 7);
    let observer = engine.clone();
    let engine: Arc<dyn DriveEngine> = Arc::new(engine);
    let result = super::provision_blocking(engine, record, None, None, &|_| Ok(()));
    assert!(matches!(
        result,
        Err(ProvisionFailure {
            cleanup_ok: true,
            ..
        })
    ));
    assert!(observer
        .events()
        .iter()
        .all(|event| event != "format_luks" && event != "delete_thin_volume"));
}

#[tokio::test]
async fn disabled_manager_returns_unavailable_status() {
    let config = DriveConfig {
        enabled: false,
        thin_pool: None,
        state_dir: PathBuf::from("/nonexistent"),
        max_size_mb: 1024,
        max_total_size_mb: 1024,
        max_drives: 1,
        max_drives_per_sandbox: 1,
        data_usage_limit_percent: 90,
        metadata_usage_limit_percent: 80,
        metadata_reserve_blocks: 16,
        luks_iter_time_ms: None,
        minimum_free_bytes: 0,
    };
    let error = match DriveManager::from_config(&config) {
        Err(error) => error,
        Ok(_) => panic!("expected managed drives to be unavailable when disabled"),
    };
    assert_eq!(error.status_code(), 503);
    assert!(error.public_message().contains("unavailable"));
}

#[tokio::test]
async fn reservation_admission_rejects_degraded_pool_before_persisting_owner() {
    let (_directory, engine, manager) = default_manager();
    let drive = create_drive(&manager, 64, false).await;
    engine.set_usage(PoolUsage {
        data_used_blocks: 0,
        data_total_blocks: 100_000,
        data_block_size_bytes: 65_536,
        metadata_used_blocks: 0,
        metadata_total_blocks: 10_000,
        needs_check: true,
    });
    let sandbox = "11111111-1111-7111-8111-111111111111";
    let result = manager.reserve(&drive.id, sandbox, false).await;
    assert!(matches!(result, Err(DriveError::Conflict(_))));
    let record = manager.get(&drive.id).await.unwrap();
    assert_eq!(record.state, DriveState::Ready);
    assert!(record.sandbox_id.is_none());
}
