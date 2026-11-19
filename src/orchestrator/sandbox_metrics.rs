use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{stream, StreamExt};
use tokio::sync::broadcast;
use tokio::time::MissedTickBehavior;
use tracing::{debug, warn};

use crate::cfg::ConfigManager;
use crate::sandbox::{
    metrics_source, GuestMetric, MetricsSourceSample, SandboxBackendFactory, SandboxMetric,
};
use crate::types::SandboxId;

use super::super::persistence::SandboxPersister;
use super::super::store::MetadataStore;
use super::super::types::{SandboxLifecycleEventType, SandboxState};
use super::super::{OrchestratorError, Result};
use super::Orchestrator;

const METRICS_PARALLELISM_FACTOR: usize = 5;
const METRICS_REQUEST_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) fn metrics_concurrency(running_sandboxes: usize) -> usize {
    running_sandboxes.div_ceil(METRICS_PARALLELISM_FACTOR)
}

#[derive(Clone)]
struct Sample {
    generation: u64,
    collected_at: Instant,
    metric: SandboxMetric,
}

/// Previous cumulative CPU reading, kept per sandbox so consecutive metrics
/// samples can be differenced into a percentage. A generation change (resume
/// after pause, crash recovery) starts a new window.
#[derive(Clone, Copy)]
struct CpuWindow {
    generation: u64,
    at: Instant,
    usage_usec: u64,
}

#[derive(Default)]
pub(super) struct SandboxMetrics {
    samples: HashMap<SandboxId, VecDeque<Sample>>,
    cpu_windows: HashMap<SandboxId, CpuWindow>,
}

impl SandboxMetrics {
    pub(super) fn prune(&mut self, now: Instant, retention: Duration) {
        self.samples.retain(|_, samples| {
            while samples
                .front()
                .is_some_and(|sample| now.duration_since(sample.collected_at) >= retention)
            {
                samples.pop_front();
            }
            !samples.is_empty()
        });
        self.cpu_windows
            .retain(|id, _| self.samples.contains_key(id));
    }

    pub(super) fn insert(
        &mut self,
        id: SandboxId,
        generation: u64,
        collected_at: Instant,
        metric: SandboxMetric,
    ) {
        self.samples.entry(id).or_default().push_back(Sample {
            generation,
            collected_at,
            metric,
        });
    }

    /// Host CPU percentage over the window since the previous reading, and
    /// records this reading as the new window start. `None` on the first
    /// sample of a generation, when there is nothing to difference against.
    pub(super) fn observe_host_reading(
        &mut self,
        id: SandboxId,
        generation: u64,
        at: Instant,
        usage_usec: u64,
        cpu_count: i32,
    ) -> Option<f32> {
        let percent = self
            .cpu_windows
            .get(&id)
            .filter(|window| window.generation == generation)
            .and_then(|window| {
                host_cpu_percent(
                    at.saturating_duration_since(window.at),
                    usage_usec.saturating_sub(window.usage_usec),
                    cpu_count,
                )
            });
        self.cpu_windows.insert(
            id,
            CpuWindow {
                generation,
                at,
                usage_usec,
            },
        );
        percent
    }

    pub(super) fn has_generation(&self, id: &SandboxId, generation: u64) -> bool {
        self.samples
            .get(id)
            .and_then(|samples| samples.back())
            .is_some_and(|sample| sample.generation == generation)
    }

    pub(super) fn history(
        &self,
        id: &SandboxId,
        start: Option<i64>,
        end: Option<i64>,
    ) -> Vec<SandboxMetric> {
        let mut samples: Vec<_> = self
            .samples
            .get(id)
            .into_iter()
            .flatten()
            .filter(|sample| {
                start.is_none_or(|timestamp| sample.metric.timestamp.timestamp() >= timestamp)
                    && end.is_none_or(|timestamp| sample.metric.timestamp.timestamp() <= timestamp)
            })
            .map(|sample| sample.metric.clone())
            .collect();
        samples.sort_by_key(|sample| sample.timestamp);
        samples
    }

    pub(super) fn latest(&self, id: &SandboxId, generation: u64) -> Option<SandboxMetric> {
        self.samples
            .get(id)
            .and_then(|samples| samples.back())
            .filter(|sample| sample.generation == generation)
            .map(|sample| sample.metric.clone())
    }
}

/// Average host CPU percentage over `window` for a VMM that consumed
/// `delta_usec` more CPU. `cpu_count` is the configured vCPU count, so one
/// fully busy vCPU reads as `100 / cpu_count` percent of the VM's capacity.
fn host_cpu_percent(window: Duration, delta_usec: u64, cpu_count: i32) -> Option<f32> {
    let wall_secs = window.as_secs_f64();
    if wall_secs <= 0.0 || cpu_count <= 0 {
        return None;
    }
    let cpu_secs = delta_usec as f64 / 1_000_000.0;
    Some((cpu_secs / (wall_secs * f64::from(cpu_count)) * 100.0) as f32)
}

/// Assembles one sample. Host fields are always present; guest fields are
/// copied only from the sources that answered.
fn build_metric(
    timestamp: chrono::DateTime<chrono::Utc>,
    source: MetricsSourceSample,
    guest: Option<GuestMetric>,
    host_cpu_pct: Option<f32>,
) -> SandboxMetric {
    let host = source.host;
    let guest_memory = source.guest_memory;
    SandboxMetric {
        timestamp,
        cpu_count: source.cpu_count,
        mem_total: source.mem_total,
        host_cpu_usec: to_i64(host.cpu_usage_usec),
        host_cpu_pct,
        host_mem_resident: to_i64(host.resident_bytes),
        host_mem_private: to_i64(host.private_bytes),
        host_mem_resident_peak: to_i64(host.resident_peak_bytes),
        guest_mem_used: guest_memory.map(|memory| to_i64(memory.used_bytes)),
        guest_mem_used_peak: guest_memory.map(|memory| to_i64(memory.used_peak_bytes)),
        guest_mem_cache: guest_memory.map(|memory| to_i64(memory.cache_bytes)),
        guest_oom_kills: guest_memory.map(|memory| to_i64(memory.oom_kills)),
        guest_alloc_stalls: guest_memory.map(|memory| to_i64(memory.alloc_stalls)),
        guest_cpu_pct: guest.as_ref().map(|guest| guest.cpu_used_pct),
        guest_disk_used: guest.as_ref().map(|guest| guest.disk_used),
        guest_disk_total: guest.as_ref().map(|guest| guest.disk_total),
    }
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

impl<S, F, P> Orchestrator<S, F, P>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    pub(super) fn start_metrics_task(this: &Arc<Self>) {
        let config = &ConfigManager::global_config().orchestrator;
        if config.metrics_interval_secs == 0 {
            return;
        }
        let mut shutdown = this.shutdown_tx.subscribe();
        let mut events = this.sandbox_event_tx.subscribe();
        let weak = Arc::downgrade(this);
        let interval = Duration::from_secs(config.metrics_interval_secs);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(interval);
            timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                let target = tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    event = events.recv() => match event {
                        Ok(event) if matches!(event.event_type, SandboxLifecycleEventType::Create | SandboxLifecycleEventType::Resume | SandboxLifecycleEventType::Fork) => Some(event.sandbox_id),
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    _ = timer.tick() => None,
                };
                let Some(this) = weak.upgrade() else {
                    break;
                };
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    _ = this.collect_sandbox_metrics(target) => {},
                }
            }
        });
    }

    pub(super) async fn collect_sandbox_metrics(&self, target: Option<SandboxId>) {
        let config = &ConfigManager::global_config().orchestrator;
        self.sandbox_metrics.lock().await.prune(
            Instant::now(),
            Duration::from_secs(config.metrics_retention_secs),
        );
        let metadata = match self.store.list().await {
            Ok(metadata) => metadata,
            Err(error) => {
                warn!(%error, "cannot enumerate sandboxes for metrics");
                return;
            }
        };
        let running_ids: Vec<_> = metadata
            .into_iter()
            .filter(|metadata| metadata.state == SandboxState::Running)
            .map(|metadata| metadata.id)
            .collect();
        let concurrency = metrics_concurrency(running_ids.len());
        let ids = running_ids
            .into_iter()
            .filter(|id| target.is_none_or(|target_id| target_id == *id));
        stream::iter(ids)
            .for_each_concurrent(concurrency, |id| async move {
                let generation = match self.proxy_routes.read().await.route(&id) {
                    Some(route) => route.version(),
                    None => return,
                };
                if target.is_some()
                    && self
                        .sandbox_metrics
                        .lock()
                        .await
                        .has_generation(&id, generation)
                {
                    return;
                }
                // Host and balloon windows come from the registry, not the
                // sandbox lock: a sandbox busy creating/snapshotting/deleting
                // still reports them.
                let Some(source) = metrics_source(id) else {
                    debug!(sandbox_id = %id, "no metrics source registered");
                    return;
                };
                let Some(reading) = source.sample() else {
                    debug!(sandbox_id = %id, "host metrics unavailable");
                    return;
                };
                // envd is optional: host and guest-memory fields are still a
                // complete sample when the guest cannot answer. Take the envd
                // handle only for the duration of the lock, never across the
                // await, so sampling never holds the sandbox lock.
                let envd = match self.sandboxes.read().await.get(&id).cloned() {
                    Some(handle) => match handle.try_lock() {
                        Ok(backend) => backend.envd(),
                        Err(_) => {
                            debug!(sandbox_id = %id, "sandbox busy; skipping guest metrics");
                            None
                        }
                    },
                    None => None,
                };
                let guest = match envd {
                    Some(envd) => {
                        match tokio::time::timeout(METRICS_REQUEST_TIMEOUT, envd.metrics()).await {
                            Ok(Ok(metric)) => Some(metric),
                            result => {
                                debug!(sandbox_id = %id, error = ?result, "guest metrics sample unavailable");
                                None
                            }
                        }
                    }
                    None => None,
                };
                if !matches!(self.store.get(&id).await, Ok(Some(metadata)) if metadata.state == SandboxState::Running) {
                    return;
                }
                let generation_is_current = self
                    .proxy_routes
                    .read()
                    .await
                    .route(&id)
                    .is_some_and(|route| route.version() == generation);
                if !generation_is_current {
                    return;
                }
                let collected_at = Instant::now();
                let timestamp = chrono::Utc::now();
                let host_cpu_pct = self.sandbox_metrics.lock().await.observe_host_reading(
                    id,
                    generation,
                    collected_at,
                    reading.host.cpu_usage_usec,
                    reading.cpu_count,
                );
                let metric = build_metric(timestamp, reading, guest, host_cpu_pct);
                self.sandbox_metrics
                    .lock()
                    .await
                    .insert(id, generation, collected_at, metric);
            })
            .await;
    }

    pub async fn sandbox_metrics_history(
        &self,
        id: SandboxId,
        start: Option<i64>,
        end: Option<i64>,
    ) -> Result<Vec<SandboxMetric>> {
        if self.store.get(&id).await?.is_none() {
            return Err(OrchestratorError::SandboxNotFound(id));
        }
        let config = &ConfigManager::global_config().orchestrator;
        let mut cache = self.sandbox_metrics.lock().await;
        cache.prune(
            Instant::now(),
            Duration::from_secs(config.metrics_retention_secs),
        );
        Ok(cache.history(&id, start, end))
    }

    pub async fn latest_sandbox_metrics(
        &self,
        ids: &[SandboxId],
    ) -> Result<HashMap<SandboxId, SandboxMetric>> {
        let config = &ConfigManager::global_config().orchestrator;
        let running_ids: HashSet<_> = self
            .store
            .list()
            .await?
            .into_iter()
            .filter(|metadata| metadata.state == SandboxState::Running)
            .map(|metadata| metadata.id)
            .collect();
        let generations: Vec<_> = {
            let routes = self.proxy_routes.read().await;
            ids.iter()
                .filter(|id| running_ids.contains(id))
                .filter_map(|id| routes.route(id).map(|route| (*id, route.version())))
                .collect()
        };
        let mut cache = self.sandbox_metrics.lock().await;
        cache.prune(
            Instant::now(),
            Duration::from_secs(config.metrics_retention_secs),
        );
        let mut result = HashMap::new();
        for (id, generation) in generations {
            if let Some(metric) = cache.latest(&id, generation) {
                result.insert(id, metric);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{GuestMemoryReading, HostMetricReading};

    fn host_reading() -> HostMetricReading {
        HostMetricReading {
            cpu_usage_usec: 0,
            resident_bytes: 0,
            private_bytes: 0,
            resident_peak_bytes: 0,
        }
    }

    fn source_sample(guest_memory: Option<GuestMemoryReading>) -> MetricsSourceSample {
        MetricsSourceSample {
            cpu_count: 2,
            mem_total: 4 * 1024 * 1024 * 1024,
            host: host_reading(),
            guest_memory,
        }
    }

    #[test]
    fn host_cpu_percent_averages_over_the_window_and_vcpus() {
        // One second of wall time and half a second of CPU on 2 vCPUs is 25%.
        assert_eq!(
            host_cpu_percent(Duration::from_secs(1), 500_000, 2),
            Some(25.0)
        );
        // A full vCPU busy on a 4-vCPU VM is 25% of the VM's capacity.
        assert_eq!(
            host_cpu_percent(Duration::from_secs(1), 1_000_000, 4),
            Some(25.0)
        );
        // No elapsed window or a bogus shape cannot produce a percentage.
        assert_eq!(host_cpu_percent(Duration::ZERO, 500_000, 2), None);
        assert_eq!(host_cpu_percent(Duration::from_secs(1), 500_000, 0), None);
        // A counter that did not move is a real zero, not a missing value.
        assert_eq!(host_cpu_percent(Duration::from_secs(1), 0, 2), Some(0.0));
    }

    #[test]
    fn cpu_window_starts_empty_and_resets_across_generations() {
        let mut metrics = SandboxMetrics::default();
        let id = SandboxId::new();
        let at = Instant::now();
        assert_eq!(
            metrics.observe_host_reading(id, 1, at, 1_000, 2),
            None,
            "the first sample of a generation has no previous reading"
        );
        assert_eq!(
            metrics.observe_host_reading(id, 1, at + Duration::from_secs(2), 3_001_000, 2),
            Some(75.0)
        );
        assert_eq!(
            metrics.observe_host_reading(id, 2, at + Duration::from_secs(3), 4_000_000, 2),
            None,
            "a generation change starts a new window"
        );
        assert_eq!(
            metrics.observe_host_reading(id, 2, at + Duration::from_secs(4), 5_000_000, 2),
            Some(50.0)
        );
    }

    #[test]
    fn metric_omits_guest_fields_when_sources_are_absent() {
        let metric = build_metric(chrono::Utc::now(), source_sample(None), None, Some(12.5));
        assert_eq!(metric.cpu_count, 2);
        assert_eq!(metric.mem_total, 4 * 1024 * 1024 * 1024);
        assert_eq!(metric.host_cpu_pct, Some(12.5));
        assert!(metric.guest_mem_used.is_none());
        assert!(metric.guest_mem_used_peak.is_none());
        assert!(metric.guest_mem_cache.is_none());
        assert!(metric.guest_oom_kills.is_none());
        assert!(metric.guest_alloc_stalls.is_none());
        assert!(metric.guest_cpu_pct.is_none());
        assert!(metric.guest_disk_used.is_none());
        assert!(metric.guest_disk_total.is_none());
    }

    #[test]
    fn metric_copies_guest_memory_and_guest_disk_when_available() {
        let metric = build_metric(
            chrono::Utc::now(),
            source_sample(Some(GuestMemoryReading {
                used_bytes: 2_000,
                used_peak_bytes: 3_000,
                cache_bytes: 400,
                oom_kills: 1,
                alloc_stalls: 2,
            })),
            Some(GuestMetric {
                cpu_used_pct: 7.5,
                disk_used: 9_000,
                disk_total: 20_000,
            }),
            None,
        );
        assert_eq!(metric.guest_mem_used, Some(2_000));
        assert_eq!(metric.guest_mem_used_peak, Some(3_000));
        assert_eq!(metric.guest_mem_cache, Some(400));
        assert_eq!(metric.guest_oom_kills, Some(1));
        assert_eq!(metric.guest_alloc_stalls, Some(2));
        assert_eq!(metric.guest_cpu_pct, Some(7.5));
        assert_eq!(metric.guest_disk_used, Some(9_000));
        assert_eq!(metric.guest_disk_total, Some(20_000));
    }
}
