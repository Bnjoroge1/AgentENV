//! Durable high-water mark for lost-counter meter generations.
//!
//! The billing consumer keeps the highest `meterGeneration` it has stored for
//! a sandbox and drops a reading whose generation is lower (it treats it as a
//! stale sample from an older meter). That makes strict increase a durability
//! problem, not just a clock problem: a node restart resets in-memory state,
//! and wall clocks can move backward.
//!
//! This ledger persists the highest generation a node has ever handed out in a
//! small RocksDB record with `Sync` durability. A lost-counter allocation
//! reads it before choosing a value and writes the chosen value back before
//! the meter can report it. The next allocation — after a restart, with a
//! backward clock, or with no checkpoint generation at all — therefore always
//! gets `durable_last + 1` or more.
//!
//! Scope: one server process owns the node's sandboxes and the ledger path, so
//! the read-modify-write is serialized in-process (see
//! `allocate_durable_generation`). A second process pointed at the same home
//! directory cannot open the RocksDB and fails closed rather than silently
//! restarting the high-water mark. Paused sandboxes are node-local, so a
//! resume on another node is not a supported path today; if that changes, the
//! generation must move with the paused record.

use std::path::PathBuf;
use std::sync::LazyLock;
#[cfg(test)]
use std::sync::Mutex;

use anyhow::Context;
use tracing::warn;

#[cfg(not(test))]
use crate::cfg::ConfigManager;
use crate::local_store::{LocalKvBatchOp, LocalKvStore, LocalStoreDurability};

/// Single record: the highest lost-counter generation allocated on this node.
///
/// The value starts with [`RECORD_MAGIC`]. A database that was recreated or
/// truncated has no record (or a record without the magic), which is
/// deliberately distinguishable from a valid high-water mark: the allocator
/// then has no durable ordering evidence and fails closed for a lost-counter
/// restart with no readable checkpoint.
const GENERATION_KEY: &[u8] = b"last_generation";

/// Initialization/version marker at the start of the record.
const RECORD_MAGIC: &[u8; 8] = b"AENVGEN1";

/// RocksDB directory under the node's `home_path`.
const LEDGER_DIR: &str = "usage-generation.db";

/// Durable, process-wide source of lost-counter generations.
pub(crate) trait GenerationLedger: Send + Sync {
    /// Highest generation previously recorded, if any.
    fn last(&self) -> Option<u64>;

    /// Durably records `generation`. Returns `false` when the value is not
    /// durable, in which case the caller must NOT report it: a generation the
    /// ledger lost could be lower than the consumer's stored value.
    fn record(&self, generation: u64) -> bool;
}

/// RocksDB-backed ledger used by the server.
pub(crate) struct DurableGenerationLedger {
    store: LocalKvStore,
}

impl DurableGenerationLedger {
    /// Open (creating if needed) the ledger at `path`. Each acknowledged
    /// [`GenerationLedger::record`] is fsynced before it returns.
    pub(crate) fn open(path: PathBuf) -> anyhow::Result<Self> {
        let store = LocalKvStore::open_blocking(path, LocalStoreDurability::Sync)
            .context("open usage generation ledger")?;
        Ok(Self { store })
    }

    #[cfg(test)]
    pub(crate) fn path_for_tests(root: &std::path::Path) -> PathBuf {
        root.join(LEDGER_DIR)
    }
}

impl GenerationLedger for DurableGenerationLedger {
    fn last(&self) -> Option<u64> {
        match self.store.get_blocking(GENERATION_KEY) {
            Ok(Some(raw)) => {
                let Some(payload) = raw.strip_prefix(RECORD_MAGIC) else {
                    warn!(
                        len = raw.len(),
                        "usage generation ledger record has no initialization marker; treating it as absent"
                    );
                    return None;
                };
                let bytes: [u8; 8] = match payload.try_into() {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        warn!(
                            len = payload.len(),
                            "usage generation ledger record is malformed; treating it as absent"
                        );
                        return None;
                    }
                };
                Some(u64::from_be_bytes(bytes))
            }
            Ok(None) => None,
            Err(error) => {
                warn!(%error, "usage generation ledger read failed; treating it as absent");
                None
            }
        }
    }

    fn record(&self, generation: u64) -> bool {
        let mut value = RECORD_MAGIC.to_vec();
        value.extend_from_slice(&generation.to_be_bytes());
        let operation = LocalKvBatchOp::put(GENERATION_KEY, value);
        match self.store.write_batch_blocking([operation]) {
            Ok(()) => true,
            Err(error) => {
                warn!(%error, generation, "usage generation ledger write failed");
                false
            }
        }
    }
}

/// In-process ledger for unit tests and for builds where the durable store is
/// intentionally not exercised.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryGenerationLedger {
    last: Mutex<Option<u64>>,
}

#[cfg(test)]
impl MemoryGenerationLedger {
    pub(crate) fn with_last(generation: u64) -> Self {
        Self {
            last: Mutex::new(Some(generation)),
        }
    }
}

#[cfg(test)]
impl GenerationLedger for MemoryGenerationLedger {
    fn last(&self) -> Option<u64> {
        *self.last.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn record(&self, generation: u64) -> bool {
        *self.last.lock().unwrap_or_else(|error| error.into_inner()) = Some(generation);
        true
    }
}

/// The ledger this build uses.
///
/// Tests get a process-wide in-memory ledger so unit tests never touch the
/// production home directory; the durable implementation is unit-tested
/// directly against a temporary directory. The server opens the real store
/// lazily on the first lost-counter allocation; a failure there is logged and
/// cached, and the caller fails closed (no meter) rather than report a
/// generation the ledger could not protect.
pub(crate) fn node_generation_ledger() -> Option<&'static dyn GenerationLedger> {
    #[cfg(test)]
    {
        // Tests that exercise the lost-counter path start from a node that
        // has allocated before; tests that verify fail-closed behavior pass an
        // explicit empty ledger instead of relying on this shared one.
        static MEMORY: LazyLock<MemoryGenerationLedger> =
            LazyLock::new(|| MemoryGenerationLedger::with_last(1_000_000));
        Some(&*MEMORY)
    }
    #[cfg(not(test))]
    {
        static DURABLE: LazyLock<Option<DurableGenerationLedger>> = LazyLock::new(|| {
            let path = ConfigManager::global_config().home_path.join(LEDGER_DIR);
            match DurableGenerationLedger::open(path.clone()) {
                Ok(ledger) => Some(ledger),
                Err(error) => {
                    warn!(
                        %error,
                        path = %path.display(),
                        "usage generation ledger unavailable; lost-counter meters will not start until the node is restarted with a writable ledger"
                    );
                    None
                }
            }
        });
        DURABLE
            .as_ref()
            .map(|ledger| ledger as &dyn GenerationLedger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::firecracker::usage_meter::choose_lost_generation;

    #[test]
    fn durable_record_survives_a_reopen() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = DurableGenerationLedger::path_for_tests(temp.path());
        let seed = 1_900_000_000_000_000u64;

        {
            let ledger = DurableGenerationLedger::open(path.clone()).expect("open ledger");
            assert_eq!(ledger.last(), None);
            assert!(ledger.record(seed));
        }

        // A fresh handle is what a process restart sees.
        let reopened = DurableGenerationLedger::open(path).expect("reopen ledger");
        assert_eq!(
            reopened.last(),
            Some(seed),
            "the high-water mark must survive a process restart"
        );
    }

    /// Losing the ledger must not look like a fresh node: the record's magic
    /// is absent after the database is recreated, and the allocator refuses to
    /// invent a generation without either durable evidence or a readable
    /// checkpoint generation.
    #[test]
    fn a_recreated_ledger_has_no_high_water_mark() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = DurableGenerationLedger::path_for_tests(temp.path());
        {
            let ledger = DurableGenerationLedger::open(path.clone()).expect("open ledger");
            assert!(ledger.record(777));
        }
        std::fs::remove_dir_all(&path).expect("delete ledger db");
        let recreated = DurableGenerationLedger::open(path).expect("recreate ledger");
        assert_eq!(recreated.last(), None);
        assert!(choose_lost_generation(None, recreated.last(), 0).is_none());
    }

    #[test]
    fn a_record_is_durable_before_it_returns() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = DurableGenerationLedger::path_for_tests(temp.path());
        let ledger = DurableGenerationLedger::open(path.clone()).expect("open ledger");
        assert!(ledger.record(42));
        // RocksDB allows one open handle per path: dropping simulates the
        // process that wrote the record going away.
        drop(ledger);
        let reopened = DurableGenerationLedger::open(path).expect("reopen ledger");
        assert_eq!(reopened.last(), Some(42));
    }
}
