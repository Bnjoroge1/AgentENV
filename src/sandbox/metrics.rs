//! Sandbox resource samples.
//!
//! [`SandboxMetric`] is one sample of `GET /sandboxes/{id}/metrics`. It is a
//! dual-source reading:
//!
//! - **Host fields** (always present) come from the host-side usage meter,
//!   which reads the Firecracker VMM process from `/proc`. They are the only
//!   fields with a fixed 1 s sampling resolution and a per-window resident
//!   peak.
//! - **Guest-memory fields** (optional) come from the balloon statistics
//!   queue. They are an estimate of what the guest believes it uses and are
//!   absent when the statistics queue is not live or its last sample is stale.
//! - **Guest-disk and guest-CPU fields** (optional) come from envd inside the
//!   guest and are absent whenever envd does not answer.
//!
//! None of this is a billing source: billing reads the cumulative counters of
//! `GET /sandboxes/{id}/usage`, which never include a guest-reported number
//! and whose all-time peak is never drained by a metrics read. See
//! `docs/src/concepts/usage-metering.md`.
//!
//! [`MetricsSource`] is the registry entry that lets the metrics collector
//! read host and balloon windows without taking the sandbox/backend lock: a
//! sandbox that is busy creating, snapshotting, or deleting still reports its
//! host metrics.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{ensure, Context, Result};
use envd::http_client::models::Metrics;

use crate::types::SandboxId;

/// One sample of `GET /sandboxes/{id}/metrics`.
#[derive(Clone, Debug)]
pub struct SandboxMetric {
    /// When the host sample was collected.
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// vCPUs the VM was configured with.
    pub cpu_count: i32,
    /// Guest memory the VM was configured with, in bytes.
    pub mem_total: i64,
    /// Host CPU time consumed by the VMM process, cumulative microseconds.
    pub host_cpu_usec: i64,
    /// Host CPU percent over the window since the previous sample, averaged
    /// over the configured vCPUs. `None` on the first sample of a meter
    /// generation, when there is no previous reading to difference against.
    pub host_cpu_pct: Option<f32>,
    /// `VmRSS + VmSwap` of the VMM process, current bytes.
    pub host_mem_resident: i64,
    /// `RssAnon + RssShmem + VmSwap` of the VMM process, current bytes.
    pub host_mem_private: i64,
    /// Largest host resident bytes observed since the previous metrics read.
    pub host_mem_resident_peak: i64,
    /// Guest used memory (`total - available`) from balloon statistics.
    pub guest_mem_used: Option<i64>,
    /// Largest guest used memory observed since the previous metrics read.
    pub guest_mem_used_peak: Option<i64>,
    /// Guest page cache (`disk_caches`) from balloon statistics.
    pub guest_mem_cache: Option<i64>,
    /// Cumulative guest OOM kills from balloon statistics.
    pub guest_oom_kills: Option<i64>,
    /// Cumulative guest allocation stalls from balloon statistics.
    pub guest_alloc_stalls: Option<i64>,
    /// Guest CPU usage percentage reported by envd.
    pub guest_cpu_pct: Option<f32>,
    /// Guest filesystem used bytes reported by envd.
    pub guest_disk_used: Option<i64>,
    /// Guest filesystem total bytes reported by envd.
    pub guest_disk_total: Option<i64>,
}

/// The subset of envd's metrics this node keeps. Guest-reported memory is
/// deliberately ignored: balloon statistics are the guest-memory source.
#[derive(Clone, Debug)]
pub struct GuestMetric {
    pub cpu_used_pct: f32,
    pub disk_used: i64,
    pub disk_total: i64,
}

impl TryFrom<Metrics> for GuestMetric {
    type Error = anyhow::Error;

    fn try_from(raw: Metrics) -> Result<Self> {
        let cpu_used_pct = raw.cpu_used_pct.context("missing cpu_used_pct")?;
        let disk_used = raw.disk_used.context("missing disk_used")?;
        let disk_total = raw.disk_total.context("missing disk_total")?;
        ensure!(
            cpu_used_pct.is_finite() && cpu_used_pct >= 0.0,
            "invalid guest CPU metrics"
        );
        ensure!(
            disk_used >= 0 && disk_total >= 0,
            "negative guest disk byte count"
        );
        Ok(Self {
            cpu_used_pct,
            disk_used,
            disk_total,
        })
    }
}

// ───────────────────────────── source readings ─────────────────────────────

/// Host-measured reading of the VMM process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostMetricReading {
    /// Cumulative host CPU microseconds (user + system).
    pub cpu_usage_usec: u64,
    pub resident_bytes: u64,
    pub private_bytes: u64,
    /// Largest resident bytes observed since the previous read; the read
    /// resets it.
    pub resident_peak_bytes: u64,
}

/// Guest-memory reading derived from the latest balloon statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuestMemoryReading {
    pub used_bytes: u64,
    /// Largest used bytes observed since the previous read; the read resets
    /// it.
    pub used_peak_bytes: u64,
    pub cache_bytes: u64,
    pub oom_kills: u64,
    pub alloc_stalls: u64,
}

/// Cloneable read handle to a sandbox's host usage meter.
pub(crate) trait HostMetricSource: Send + Sync {
    /// Current gauges and cumulative CPU, with the resident window peak
    /// drained by this call. `None` when the meter is not attached.
    fn take_host_reading(&self) -> Option<HostMetricReading>;
}

/// Cloneable read handle to a sandbox's balloon statistics.
pub(crate) trait GuestMemorySource: Send + Sync {
    /// Latest guest-memory reading with the used-memory window peak drained
    /// by this call. `None` when statistics are absent or stale.
    fn take_guest_memory_reading(&self) -> Option<GuestMemoryReading>;
}

/// One collection-time read of a sandbox's window sources.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MetricsSourceSample {
    pub cpu_count: i32,
    pub mem_total: i64,
    pub host: HostMetricReading,
    pub guest_memory: Option<GuestMemoryReading>,
}

/// Cloneable source of a sandbox's metrics windows. The sandbox owner
/// replaces the attached handles when the meter or balloon controller is
/// restarted (pause/resume), while the registry keeps one clone.
#[derive(Clone)]
pub(crate) struct MetricsSource {
    state: Arc<Mutex<MetricsSourceState>>,
}

struct MetricsSourceState {
    host: Option<Arc<dyn HostMetricSource>>,
    guest_memory: Option<Arc<dyn GuestMemorySource>>,
    cpu_count: i32,
    mem_total: i64,
}

impl MetricsSource {
    pub(crate) fn new(cpu_count: i32, mem_total: i64) -> Self {
        Self {
            state: Arc::new(Mutex::new(MetricsSourceState {
                host: None,
                guest_memory: None,
                cpu_count,
                mem_total,
            })),
        }
    }

    pub(crate) fn set_host(&self, host: Option<Arc<dyn HostMetricSource>>) {
        self.lock().host = host;
    }

    pub(crate) fn set_guest_memory(&self, guest_memory: Option<Arc<dyn GuestMemorySource>>) {
        self.lock().guest_memory = guest_memory;
    }

    /// Updates the configured shape, e.g. after a snapshot resume reveals the
    /// machine's real vCPU/memory count.
    pub(crate) fn set_shape(&self, cpu_count: i32, mem_total: i64) {
        let mut state = self.lock();
        state.cpu_count = cpu_count;
        state.mem_total = mem_total;
    }

    /// Reads both windows. `None` when no host meter is attached: a sample
    /// without host fields is never emitted.
    pub(crate) fn sample(&self) -> Option<MetricsSourceSample> {
        let (cpu_count, mem_total, host, guest_memory) = {
            let state = self.lock();
            (
                state.cpu_count,
                state.mem_total,
                state.host.clone(),
                state.guest_memory.clone(),
            )
        };
        let host = host?.take_host_reading()?;
        let guest_memory = guest_memory.and_then(|source| source.take_guest_memory_reading());
        Some(MetricsSourceSample {
            cpu_count,
            mem_total,
            host,
            guest_memory,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MetricsSourceState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

// ───────────────────────────── registry ─────────────────────────────

struct RegisteredSource {
    token: u64,
    source: MetricsSource,
}

static SOURCES: LazyLock<Mutex<HashMap<SandboxId, RegisteredSource>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Removes its registry entry on drop. Held by the sandbox backend, so a
/// deleted sandbox can never leave a source behind.
pub(crate) struct MetricsSourceRegistration {
    id: SandboxId,
    token: u64,
}

impl Drop for MetricsSourceRegistration {
    fn drop(&mut self) {
        let mut sources = SOURCES.lock().unwrap_or_else(|error| error.into_inner());
        if sources
            .get(&self.id)
            .is_some_and(|entry| entry.token == self.token)
        {
            sources.remove(&self.id);
        }
    }
}

/// Publishes `source` for `id` to the metrics collector. Re-registering the
/// same id replaces the previous entry; the older registration's drop is a
/// no-op.
pub(crate) fn register_metrics_source(
    id: SandboxId,
    source: MetricsSource,
) -> MetricsSourceRegistration {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    SOURCES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(id, RegisteredSource { token, source });
    MetricsSourceRegistration { id, token }
}

/// The source registered for `id`, if its sandbox is still alive. Cloning is
/// cheap and does not take the sandbox/backend lock.
pub(crate) fn metrics_source(id: SandboxId) -> Option<MetricsSource> {
    SOURCES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&id)
        .map(|entry| entry.source.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeHost(std::sync::Mutex<Option<HostMetricReading>>);

    impl HostMetricSource for FakeHost {
        fn take_host_reading(&self) -> Option<HostMetricReading> {
            self.0.lock().unwrap().take()
        }
    }

    #[test]
    fn sample_requires_host_reading_and_keeps_guest_memory_optional() {
        let source = MetricsSource::new(2, 4096);
        assert!(source.sample().is_none(), "no host meter means no sample");

        let host = Arc::new(FakeHost::default());
        source.set_host(Some(host.clone()));
        assert!(
            source.sample().is_none(),
            "empty host window is not a sample"
        );

        *host.0.lock().unwrap() = Some(HostMetricReading {
            cpu_usage_usec: 1_000,
            resident_bytes: 2_000,
            private_bytes: 1_500,
            resident_peak_bytes: 2_500,
        });
        let sample = source.sample().expect("host reading");
        assert_eq!(sample.cpu_count, 2);
        assert_eq!(sample.mem_total, 4096);
        assert_eq!(sample.host.resident_peak_bytes, 2_500);
        assert!(sample.guest_memory.is_none());

        // A snapshot resume can reveal a different machine shape.
        source.set_shape(4, 8192);
        *host.0.lock().unwrap() = Some(HostMetricReading::default());
        let sample = source.sample().expect("host reading after shape update");
        assert_eq!(sample.cpu_count, 4);
        assert_eq!(sample.mem_total, 8192);
    }

    #[test]
    fn registration_replaces_and_detaches_by_token() {
        let first = SandboxId::new();
        let guard = register_metrics_source(first, MetricsSource::new(1, 1024));
        assert!(metrics_source(first).is_some());

        let second = register_metrics_source(first, MetricsSource::new(2, 2048));
        // Dropping the superseded guard must not remove the newer entry.
        drop(guard);
        assert!(metrics_source(first).is_some());
        drop(second);
        assert!(metrics_source(first).is_none());
    }

    #[test]
    fn guest_metric_keeps_only_envd_cpu_and_disk() {
        let raw: Metrics = serde_json::from_value(serde_json::json!({
            "ts": 1700000000, "cpu_count": 2, "cpu_used_pct": 50.0,
            "mem_used": 4294967296i64, "mem_total": 8589934592i64,
            "mem_cache": 3221225472i64, "disk_used": 17179869184i64,
            "disk_total": 34359738368i64
        }))
        .unwrap();
        let guest = GuestMetric::try_from(raw.clone()).unwrap();
        assert_eq!(guest.cpu_used_pct, 50.0);
        assert_eq!(guest.disk_used, 17179869184);
        assert_eq!(guest.disk_total, 34359738368);

        let mut missing = raw;
        missing.disk_used = None;
        assert!(GuestMetric::try_from(missing).is_err());
    }

    #[test]
    fn sandbox_metric_maps_to_the_api_model_with_optional_guest_fields() {
        let sample = SandboxMetric {
            timestamp: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            cpu_count: 2,
            mem_total: 8_589_934_592,
            host_cpu_usec: 1_500_000,
            host_cpu_pct: Some(25.0),
            host_mem_resident: 4_294_967_296,
            host_mem_private: 2_147_483_648,
            host_mem_resident_peak: 4_500_000_000,
            guest_mem_used: Some(1_073_741_824),
            guest_mem_used_peak: Some(2_147_483_648),
            guest_mem_cache: Some(536_870_912),
            guest_oom_kills: Some(0),
            guest_alloc_stalls: Some(1),
            guest_cpu_pct: Some(25.0),
            guest_disk_used: Some(17_179_869_184),
            guest_disk_total: Some(34_359_738_368),
        };
        let response: agentenv_http_server::models::SandboxMetric = sample.clone().into();
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(json["timestampUnix"], 1_700_000_000i64);
        assert_eq!(json["cpuCount"], 2);
        assert_eq!(json["hostCpuUsec"], 1_500_000i64);
        assert_eq!(json["hostCpuPct"], 25.0);
        assert_eq!(json["hostMemResidentPeak"], 4_500_000_000i64);
        assert_eq!(json["guestMemUsed"], 1_073_741_824i64);
        assert_eq!(json["guestDiskTotal"], 34_359_738_368i64);

        let without_guest = SandboxMetric {
            guest_mem_used: None,
            guest_mem_used_peak: None,
            guest_mem_cache: None,
            guest_oom_kills: None,
            guest_alloc_stalls: None,
            guest_cpu_pct: None,
            guest_disk_used: None,
            guest_disk_total: None,
            host_cpu_pct: None,
            ..sample.clone()
        };
        let response: agentenv_http_server::models::SandboxMetric = without_guest.into();
        let json = serde_json::to_value(response).unwrap();
        for key in [
            "hostCpuPct",
            "guestMemUsed",
            "guestMemUsedPeak",
            "guestMemCache",
            "guestOomKills",
            "guestAllocStalls",
            "guestCpuPct",
            "guestDiskUsed",
            "guestDiskTotal",
        ] {
            assert!(
                json.get(key).is_none(),
                "{key} must be absent, not zero, when its source did not answer"
            );
        }
        assert_eq!(json["hostMemResident"], 4_294_967_296i64);
    }
}
