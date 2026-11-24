//! Generic warm resource pool with watermark-based maintenance.
//!
//! This crate provides reusable pool mechanics for resources that are expensive
//! to create but can be reset and reused. It handles:
//! - Watermark-based refill/drain decisions
//! - Background maintenance worker with condvar signaling
//! - Shutdown coordination with safe resource cleanup
//! - Process exit hooks for static singleton pools
//!
//! Resource-specific create/reset/delete logic is provided via trait hooks.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;

use metrics::{counter, gauge, histogram};

// Operator metrics, labelled by the pool's `&'static str` name (a bounded set:
// network, firecracker, block). Keep the entry-age name in sync with the
// bucket override in `crates/observability`.
const READY_GAUGE: &str = "agentenv_warm_pool_ready";
const TARGET_GAUGE: &str = "agentenv_warm_pool_target";
const INFLIGHT_REFILLS_GAUGE: &str = "agentenv_warm_pool_inflight_refills";
const ACQUIRE_COUNTER: &str = "agentenv_warm_pool_acquire_total";
const REFILL_COUNTER: &str = "agentenv_warm_pool_refill_total";
const REFILL_DURATION_HISTOGRAM: &str = "agentenv_warm_pool_refill_duration_seconds";
const ENTRY_AGE_HISTOGRAM: &str = "agentenv_warm_pool_entry_age_seconds";

/// Action computed by watermark logic for the maintenance worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolMaintenanceAction {
    /// Refill the pool by creating N new resources.
    Fill(usize),
    /// Drain N excess resources from the pool.
    Drain(usize),
    /// Pool is within watermarks; no action needed.
    Idle,
}

/// Signal state for the maintenance worker condvar.
#[derive(Debug, Default)]
struct PoolMaintenanceSignal {
    /// Work is pending (refill or drain needed).
    pending: bool,
    /// Worker should exit.
    stop: bool,
}

/// Configuration for a warm pool.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// Target lower bound for idle resource count.
    pub low_watermark: usize,
    /// Upper bound for idle resource count.
    ///
    /// Maintenance starts by refilling toward `low_watermark`, then grows the
    /// refill target geometrically toward this bound when acquisitions drain
    /// the pool below the low watermark. It is only a strict insertion cap when
    /// maintenance is disabled.
    pub high_watermark: usize,
    /// Enable background maintenance worker.
    pub maintenance_enabled: bool,
    /// Advisory flag for callers that can prewarm once a reusable resource
    /// shape is known. `WarmPool` itself only owns generic pool mechanics.
    pub startup_prewarm: bool,
}

impl PoolConfig {
    /// Validate and normalize config values.
    pub fn validate(mut self) -> Self {
        if self.low_watermark > self.high_watermark {
            tracing::warn!(
                low = self.low_watermark,
                high = self.high_watermark,
                "low_watermark > high_watermark; clamping low to high"
            );
            self.low_watermark = self.high_watermark;
        }
        self
    }
}

/// Generic warm pool for reusable resources.
///
/// `T` is the pooled resource type. Resource-specific create/reset/delete
/// logic is provided via closures or trait objects passed to pool methods.
///
/// `T` must be `Send` because resources may be created/destroyed on the
/// maintenance worker thread.
///
/// The built-in maintenance worker requires `start_maintenance_worker` to be
/// called on a `&'static WarmPool<T>` because the worker thread owns the
/// callback for the rest of the pool lifetime.
///
/// With maintenance enabled, `high_watermark` is a drain target rather than a
/// strict insertion cap. Release paths may temporarily exceed it, and the
/// maintenance worker is expected to drain excess resources.
pub struct WarmPool<T: Send> {
    /// Bounded `pool` metric label identifying this pool.
    name: &'static str,
    /// Idle resources ready for reuse, oldest first.
    pool: Mutex<VecDeque<IdleEntry<T>>>,
    /// Watermark config.
    config: PoolConfig,
    /// Current refill target. Starts at the low watermark and grows toward the
    /// high watermark under acquisition pressure. This intentionally ratchets
    /// upward for the process lifetime: after a node observes bursty demand, it
    /// keeps extra warm capacity instead of shrinking back to cold-start
    /// behavior.
    fill_target: Mutex<usize>,
    /// Background maintenance worker state.
    maintenance_signal: Mutex<PoolMaintenanceSignal>,
    /// Wakes the maintenance worker.
    maintenance_cv: Condvar,
    /// Maintenance worker thread handle.
    maintenance_worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Ensures the maintenance worker only starts once.
    maintenance_started: AtomicBool,
    /// Rejects new allocations once shutdown cleanup starts.
    shutting_down: AtomicBool,
    /// Refills currently creating a resource (see [`WarmPool::begin_refill`]).
    inflight_refills: AtomicUsize,
}

/// An idle resource and when it entered the pool.
struct IdleEntry<T> {
    resource: T,
    idle_since: Instant,
}

impl<T> IdleEntry<T> {
    fn new(resource: T) -> Self {
        Self {
            resource,
            idle_since: Instant::now(),
        }
    }
}

/// Tracks one in-flight refill attempt for metrics.
///
/// Created by [`WarmPool::begin_refill`] before a resource is created. Call
/// [`RefillGuard::succeeded`] once the resource exists; dropping the guard
/// any other way (error return, panic, cancellation) records a failed refill.
pub struct RefillGuard<'a, T: Send> {
    pool: &'a WarmPool<T>,
    started: Instant,
    succeeded: bool,
}

impl<T: Send> RefillGuard<'_, T> {
    /// Record the refill as successful and release the in-flight slot.
    pub fn succeeded(mut self) {
        self.succeeded = true;
    }
}

impl<T: Send> Drop for RefillGuard<'_, T> {
    fn drop(&mut self) {
        let name = self.pool.name;
        let outcome = if self.succeeded { "ok" } else { "failed" };
        counter!(REFILL_COUNTER, "pool" => name, "outcome" => outcome).increment(1);
        histogram!(REFILL_DURATION_HISTOGRAM, "pool" => name)
            .record(self.started.elapsed().as_secs_f64());
        let inflight = self.pool.inflight_refills.fetch_sub(1, Ordering::AcqRel) - 1;
        gauge!(INFLIGHT_REFILLS_GAUGE, "pool" => name).set(inflight as f64);
    }
}

impl<T: Send> WarmPool<T> {
    /// Create a new warm pool with the given config.
    ///
    /// `name` is the bounded `pool` label on the pool's metrics.
    pub fn new(name: &'static str, config: PoolConfig) -> Self {
        let config = config.validate();
        let fill_target = config.low_watermark.min(config.high_watermark);
        let pool = Self {
            name,
            pool: Mutex::new(VecDeque::new()),
            fill_target: Mutex::new(fill_target),
            config,
            maintenance_signal: Mutex::new(PoolMaintenanceSignal::default()),
            maintenance_cv: Condvar::new(),
            maintenance_worker: Mutex::new(None),
            maintenance_started: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            inflight_refills: AtomicUsize::new(0),
        };
        // Create every counter series up front so `rate()` sees them from zero.
        for result in ["hit", "miss"] {
            counter!(ACQUIRE_COUNTER, "pool" => name, "result" => result).increment(0);
        }
        for outcome in ["ok", "failed"] {
            counter!(REFILL_COUNTER, "pool" => name, "outcome" => outcome).increment(0);
        }
        pool.publish_gauges(&pool.pool.lock().unwrap());
        pool
    }

    /// Set the ready, target and in-flight gauges. The caller passes the
    /// queue's lock guard so the ready count is read and published while the
    /// queue is still locked: a published gauge can never be overwritten by a
    /// concurrent caller's older length.
    fn publish_gauges(&self, pool: &MutexGuard<'_, VecDeque<IdleEntry<T>>>) {
        gauge!(READY_GAUGE, "pool" => self.name).set(pool.len() as f64);
        {
            // Read the target and set its gauge under the same lock that
            // `grow_fill_target_after_pressure` uses to write the target and
            // its gauge, so publications of a stale target cannot interleave.
            let target = self.fill_target.lock().unwrap();
            gauge!(TARGET_GAUGE, "pool" => self.name)
                .set((*target).min(self.config.high_watermark) as f64);
        }
        gauge!(INFLIGHT_REFILLS_GAUGE, "pool" => self.name)
            .set(self.inflight_refills.load(Ordering::Acquire) as f64);
    }

    /// Count one acquire attempt and, on a hit, record how long the entry sat idle.
    fn finish_acquire(&self, entry: Option<IdleEntry<T>>) -> Option<T> {
        match entry {
            Some(entry) => {
                counter!(ACQUIRE_COUNTER, "pool" => self.name, "result" => "hit").increment(1);
                histogram!(ENTRY_AGE_HISTOGRAM, "pool" => self.name)
                    .record(entry.idle_since.elapsed().as_secs_f64());
                Some(entry.resource)
            }
            None => {
                self.record_acquire_miss();
                None
            }
        }
    }

    /// Count an acquire attempt that found no usable warm resource.
    ///
    /// `try_acquire` and `try_acquire_where` do this themselves; callers use it
    /// only for requests they turn away before consulting the pool (for example
    /// a request shape the pool's resources can never satisfy).
    pub fn record_acquire_miss(&self) {
        counter!(ACQUIRE_COUNTER, "pool" => self.name, "result" => "miss").increment(1);
    }

    /// Start tracking a refill attempt. Hold the guard while the replacement
    /// resource is created and mark it with [`RefillGuard::succeeded`].
    pub fn begin_refill(&self) -> RefillGuard<'_, T> {
        let inflight = self.inflight_refills.fetch_add(1, Ordering::AcqRel) + 1;
        gauge!(INFLIGHT_REFILLS_GAUGE, "pool" => self.name).set(inflight as f64);
        RefillGuard {
            pool: self,
            started: Instant::now(),
            succeeded: false,
        }
    }

    /// Check if the pool is shutting down.
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    /// Return the validated pool configuration.
    pub fn config(&self) -> &PoolConfig {
        &self.config
    }

    /// Return the current number of idle resources.
    pub fn len(&self) -> usize {
        self.pool.lock().unwrap().len()
    }

    /// Return whether the pool currently has no idle resources.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Compute the maintenance action based on current pool size.
    pub fn compute_maintenance_action(&self, pool_len: usize) -> PoolMaintenanceAction {
        let fill_target = self.current_fill_target();
        if pool_len < fill_target {
            let to_fill = fill_target.saturating_sub(pool_len);
            if to_fill > 0 {
                return PoolMaintenanceAction::Fill(to_fill);
            }
        }
        if pool_len > self.config.high_watermark {
            // Drain the full excess in one maintenance cycle. Resource-specific
            // cleanup happens outside the pool lock, and shutdown paths already
            // have to tolerate draining the whole pool.
            let to_drain = pool_len - self.config.high_watermark;
            if to_drain > 0 {
                return PoolMaintenanceAction::Drain(to_drain);
            }
        }
        PoolMaintenanceAction::Idle
    }

    fn current_fill_target(&self) -> usize {
        (*self.fill_target.lock().unwrap()).min(self.config.high_watermark)
    }

    fn grow_fill_target_after_pressure(&self, pool_len: usize) {
        if pool_len >= self.config.low_watermark || self.config.high_watermark == 0 {
            return;
        }

        let low = self.config.low_watermark.min(self.config.high_watermark);
        let mut target = self.fill_target.lock().unwrap();
        let next = (*target)
            .max(low)
            .max(1)
            .saturating_mul(2)
            .min(self.config.high_watermark);
        *target = next;
        gauge!(TARGET_GAUGE, "pool" => self.name).set(next.min(self.config.high_watermark) as f64);
    }

    fn record_acquisition_pressure(&self, pool_len: usize) {
        self.grow_fill_target_after_pressure(pool_len);
        if matches!(
            self.compute_maintenance_action(pool_len),
            PoolMaintenanceAction::Fill(_)
        ) {
            self.request_maintenance();
        }
    }

    /// Request the maintenance worker to wake up and check watermarks.
    pub fn request_maintenance(&self) {
        if !self.config.maintenance_enabled || self.is_shutting_down() {
            return;
        }

        let mut signal = self.maintenance_signal.lock().unwrap();
        if signal.stop {
            return;
        }
        signal.pending = true;
        self.maintenance_cv.notify_one();
    }

    /// Try to acquire a resource from the pool (fast path).
    ///
    /// Returns `Some(resource)` if one is available, `None` if the pool is empty.
    /// Acquisition pressure grows the refill target and wakes maintenance even
    /// on a miss, allowing a burst that starts from an empty pool to influence
    /// future warm capacity.
    pub fn try_acquire(&self) -> Option<T> {
        if self.is_shutting_down() {
            return self.finish_acquire(None);
        }
        let mut pool = self.pool.lock().unwrap();
        let entry = pool.pop_front();
        let next_pool_len = pool.len();
        self.publish_gauges(&pool);
        drop(pool);
        self.record_acquisition_pressure(next_pool_len);
        self.finish_acquire(entry)
    }

    /// Try to acquire the first resource matching `predicate`.
    ///
    /// This is useful when only some idle resources are reusable for a request.
    pub fn try_acquire_where(&self, mut predicate: impl FnMut(&T) -> bool) -> Option<T> {
        if self.is_shutting_down() {
            return self.finish_acquire(None);
        }
        let mut pool = self.pool.lock().unwrap();
        let entry = pool
            .iter()
            .position(|entry| predicate(&entry.resource))
            .and_then(|idx| pool.remove(idx));
        let next_pool_len = pool.len();
        self.publish_gauges(&pool);
        drop(pool);
        self.record_acquisition_pressure(next_pool_len);
        self.finish_acquire(entry)
    }

    /// Try to enqueue an idle resource only if the pool is below the high watermark.
    ///
    /// This is intended for maintenance refill paths that have just created a
    /// resource and need a final bounded insert before publishing it as idle.
    pub fn try_push_bounded(&self, resource: T) -> Result<(), T> {
        if !self.is_shutting_down() {
            let mut pool = self.pool.lock().unwrap();
            if !self.is_shutting_down() && pool.len() < self.config.high_watermark {
                pool.push_back(IdleEntry::new(resource));
                self.publish_gauges(&pool);
                return Ok(());
            }
        }
        Err(resource)
    }

    /// Drain one idle resource from the back of the pool.
    pub fn try_drain_one(&self) -> Option<T> {
        let mut pool = self.pool.lock().unwrap();
        let entry = pool.pop_back();
        self.publish_gauges(&pool);
        entry.map(|entry| entry.resource)
    }

    /// Return a resource to the pool.
    ///
    /// If maintenance is enabled, enqueues the resource even when the pool is
    /// above the high watermark so the maintenance worker owns all drain
    /// decisions. If maintenance is disabled, respects the high watermark and
    /// returns `Err(resource)` when the pool is full.
    pub fn release(&self, resource: T) -> Result<(), T> {
        if !self.is_shutting_down() {
            let mut pool = self.pool.lock().unwrap();
            // Re-check after taking the lock to avoid racing shutdown.
            if !self.is_shutting_down()
                && (self.config.maintenance_enabled || pool.len() < self.config.high_watermark)
            {
                let next_pool_len = pool.len() + 1;
                pool.push_back(IdleEntry::new(resource));
                self.publish_gauges(&pool);
                drop(pool);
                if next_pool_len < self.config.low_watermark
                    || next_pool_len > self.config.high_watermark
                {
                    self.request_maintenance();
                }
                return Ok(());
            }
        }
        // Pool is full or shutting down: return the resource to the caller.
        Err(resource)
    }

    /// Drain all resources from the pool and return them.
    ///
    /// This is intended for shutdown cleanup. After calling this, the pool
    /// rejects new releases.
    pub fn drain_all(&self) -> Vec<T> {
        self.shutting_down.store(true, Ordering::Release);
        self.stop_maintenance_worker();

        let mut pool = self.pool.lock().unwrap();
        let drained = pool.drain(..).map(|entry| entry.resource).collect();
        self.publish_gauges(&pool);
        drained
    }

    /// Start the background maintenance worker if not already started.
    ///
    /// The worker runs the provided `run_cycle` closure in a loop, which
    /// should call `compute_maintenance_action` and perform the necessary
    /// create/delete operations.
    pub fn start_maintenance_worker<F>(&'static self, run_cycle: F)
    where
        F: Fn() + Send + 'static,
    {
        if !self.config.maintenance_enabled {
            return;
        }
        if self.maintenance_started.swap(true, Ordering::AcqRel) {
            return;
        }

        match std::thread::Builder::new()
            .name("warm-pool-maintenance".to_string())
            .spawn(move || self.maintenance_worker_loop(run_cycle))
        {
            Ok(handle) => {
                *self.maintenance_worker.lock().unwrap() = Some(handle);
                self.request_maintenance();
            }
            Err(err) => {
                self.maintenance_started.store(false, Ordering::Release);
                tracing::warn!(error = %err, "failed to start warm pool maintenance worker");
            }
        }
    }

    fn maintenance_worker_loop<F>(&self, run_cycle: F)
    where
        F: Fn(),
    {
        let mut has_immediate_work = false;
        loop {
            if !has_immediate_work {
                let mut signal = self.maintenance_signal.lock().unwrap();
                while !signal.stop && !signal.pending {
                    signal = self.maintenance_cv.wait(signal).unwrap();
                }
                if signal.stop {
                    break;
                }
                signal.pending = false;
            }

            if self.is_shutting_down() {
                break;
            }

            self.publish_gauges(&self.pool.lock().unwrap());
            run_cycle();

            if self.is_shutting_down() {
                break;
            }

            has_immediate_work = {
                let pool_len = self.pool.lock().unwrap().len();
                !matches!(
                    self.compute_maintenance_action(pool_len),
                    PoolMaintenanceAction::Idle
                )
            };
        }
    }

    fn stop_maintenance_worker(&self) {
        if !self.maintenance_started.load(Ordering::Acquire) {
            return;
        }

        {
            let mut signal = self.maintenance_signal.lock().unwrap();
            signal.stop = true;
            signal.pending = true;
            self.maintenance_cv.notify_all();
        }

        if let Some(handle) = self.maintenance_worker.lock().unwrap().take() {
            if let Err(err) = handle.join() {
                tracing::warn!(?err, "warm pool maintenance worker panicked during join");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_validation_clamps_low_to_high() {
        let config = PoolConfig {
            low_watermark: 64,
            high_watermark: 32,
            maintenance_enabled: true,
            startup_prewarm: false,
        }
        .validate();
        assert_eq!(config.low_watermark, 32);
        assert_eq!(config.high_watermark, 32);
    }

    #[test]
    fn compute_maintenance_action_fills_to_initial_low_watermark() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 4,
                high_watermark: 10,
                maintenance_enabled: true,
                startup_prewarm: false,
            },
        );
        assert_eq!(
            pool.compute_maintenance_action(2),
            PoolMaintenanceAction::Fill(2)
        );
        assert_eq!(
            pool.compute_maintenance_action(7),
            PoolMaintenanceAction::Idle
        );
    }

    #[test]
    fn acquisition_pressure_grows_fill_target_geometrically() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 2,
                high_watermark: 10,
                maintenance_enabled: true,
                startup_prewarm: false,
            },
        );

        assert_eq!(
            pool.compute_maintenance_action(0),
            PoolMaintenanceAction::Fill(2)
        );

        pool.release(1).unwrap();
        pool.release(2).unwrap();
        assert_eq!(pool.try_acquire(), Some(1));
        assert_eq!(
            pool.compute_maintenance_action(1),
            PoolMaintenanceAction::Fill(3)
        );

        assert_eq!(pool.try_acquire(), Some(2));
        assert_eq!(
            pool.compute_maintenance_action(0),
            PoolMaintenanceAction::Fill(8)
        );
    }

    #[test]
    fn acquisition_misses_grow_fill_target_geometrically() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 2,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );

        assert_eq!(pool.try_acquire(), None);
        assert_eq!(
            pool.compute_maintenance_action(0),
            PoolMaintenanceAction::Fill(4)
        );

        assert_eq!(pool.try_acquire(), None);
        assert_eq!(
            pool.compute_maintenance_action(0),
            PoolMaintenanceAction::Fill(8)
        );

        assert_eq!(pool.try_acquire_where(|_| true), None);
        assert_eq!(
            pool.compute_maintenance_action(0),
            PoolMaintenanceAction::Fill(10)
        );
    }

    #[test]
    fn acquisition_miss_requests_maintenance() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 2,
                high_watermark: 10,
                maintenance_enabled: true,
                startup_prewarm: false,
            },
        );

        assert!(!pool.maintenance_signal.lock().unwrap().pending);
        assert_eq!(pool.try_acquire(), None);
        assert!(pool.maintenance_signal.lock().unwrap().pending);
    }

    #[test]
    fn compute_maintenance_action_drains_above_high() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 2,
                high_watermark: 4,
                maintenance_enabled: true,
                startup_prewarm: false,
            },
        );
        assert_eq!(
            pool.compute_maintenance_action(8),
            PoolMaintenanceAction::Drain(4)
        );
        assert_eq!(
            pool.compute_maintenance_action(4),
            PoolMaintenanceAction::Idle
        );
    }

    #[test]
    fn try_acquire_returns_none_when_empty() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        assert!(pool.try_acquire().is_none());
    }

    #[test]
    fn try_acquire_returns_resource_when_available() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        pool.release(42).unwrap();
        assert_eq!(pool.try_acquire(), Some(42));
    }

    #[test]
    fn release_respects_high_watermark_when_maintenance_disabled() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 2,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        assert!(pool.release(1).is_ok());
        assert!(pool.release(2).is_ok());
        assert_eq!(pool.release(3), Err(3));
    }

    #[test]
    fn release_allows_maintenance_worker_to_drain_above_high_watermark() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 2,
                maintenance_enabled: true,
                startup_prewarm: false,
            },
        );
        assert!(pool.release(1).is_ok());
        assert!(pool.release(2).is_ok());
        assert!(pool.release(3).is_ok());
        assert_eq!(pool.pool.lock().unwrap().len(), 3);
    }

    #[test]
    fn drain_all_empties_pool_and_sets_shutting_down() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        pool.release(1).unwrap();
        pool.release(2).unwrap();
        let drained = pool.drain_all();
        assert_eq!(drained, vec![1, 2]);
        assert!(pool.is_shutting_down());
        assert!(pool.pool.lock().unwrap().is_empty());
    }

    #[test]
    fn try_acquire_returns_none_after_shutdown() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        pool.release(42).unwrap();
        pool.drain_all();
        assert!(pool.try_acquire().is_none());
    }

    #[test]
    fn release_rejects_after_shutdown() {
        let pool = WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark: 0,
                high_watermark: 10,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        );
        pool.drain_all();
        assert_eq!(pool.release(42), Err(42));
    }

    /// Metric capture through a thread-local [`DebuggingRecorder`], so the tests
    /// never install a global recorder and stay safe under parallel test threads.
    ///
    /// `Snapshotter::snapshot` resets what it reads, so [`Recorded::observe`]
    /// folds each snapshot into running totals: counters and histogram sample
    /// counts accumulate, while gauges hold the values of the latest snapshot
    /// (take one `observe` per group of gauge assertions).
    mod recorded {
        use std::collections::HashMap;

        use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};

        type Series = (String, Vec<(String, String)>);

        pub(super) struct Recorded {
            snapshotter: Snapshotter,
            counters: HashMap<Series, u64>,
            gauges: HashMap<Series, f64>,
            histogram_samples: HashMap<Series, usize>,
            histogram_values: HashMap<Series, Vec<f64>>,
        }

        pub(super) fn with_recorder<R>(f: impl FnOnce(&mut Recorded) -> R) -> R {
            let recorder = DebuggingRecorder::new();
            let mut recorded = Recorded {
                snapshotter: recorder.snapshotter(),
                counters: HashMap::new(),
                gauges: HashMap::new(),
                histogram_samples: HashMap::new(),
                histogram_values: HashMap::new(),
            };
            ::metrics::with_local_recorder(&recorder, || f(&mut recorded))
        }

        fn series(name: &str, labels: &[(&str, &str)]) -> Series {
            let mut labels: Vec<(String, String)> = labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            labels.sort();
            (name.to_owned(), labels)
        }

        impl Recorded {
            pub(super) fn observe(&mut self) {
                self.gauges.clear();
                for (key, _unit, _description, value) in self.snapshotter.snapshot().into_vec() {
                    let key = key.key();
                    let labels: Vec<(&str, &str)> =
                        key.labels().map(|l| (l.key(), l.value())).collect();
                    let series = series(key.name(), &labels);
                    match value {
                        DebugValue::Counter(value) => {
                            *self.counters.entry(series).or_default() += value
                        }
                        DebugValue::Gauge(value) => {
                            self.gauges.insert(series, value.into_inner());
                        }
                        DebugValue::Histogram(values) => {
                            *self.histogram_samples.entry(series.clone()).or_default() +=
                                values.len();
                            self.histogram_values
                                .entry(series)
                                .or_default()
                                .extend(values.iter().map(|value| value.0))
                        }
                    }
                }
            }

            pub(super) fn counter(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
                *self
                    .counters
                    .get(&series(name, labels))
                    .unwrap_or_else(|| panic!("counter {name} {labels:?} was not recorded"))
            }

            pub(super) fn gauge(&self, name: &str, labels: &[(&str, &str)]) -> f64 {
                *self
                    .gauges
                    .get(&series(name, labels))
                    .unwrap_or_else(|| panic!("gauge {name} {labels:?} was not recorded"))
            }

            pub(super) fn histogram_samples(&self, name: &str, labels: &[(&str, &str)]) -> usize {
                *self
                    .histogram_samples
                    .get(&series(name, labels))
                    .unwrap_or_else(|| panic!("histogram {name} {labels:?} was not recorded"))
            }

            pub(super) fn histogram_values(&self, name: &str, labels: &[(&str, &str)]) -> &[f64] {
                self.histogram_values
                    .get(&series(name, labels))
                    .map(Vec::as_slice)
                    .unwrap_or_default()
            }
        }
    }

    const POOL: &[(&str, &str)] = &[("pool", "test")];
    const HIT: &[(&str, &str)] = &[("pool", "test"), ("result", "hit")];
    const MISS: &[(&str, &str)] = &[("pool", "test"), ("result", "miss")];
    const REFILL_OK: &[(&str, &str)] = &[("pool", "test"), ("outcome", "ok")];
    const REFILL_FAILED: &[(&str, &str)] = &[("pool", "test"), ("outcome", "failed")];

    fn test_pool(low_watermark: usize, high_watermark: usize) -> WarmPool<u32> {
        WarmPool::<u32>::new(
            "test",
            PoolConfig {
                low_watermark,
                high_watermark,
                maintenance_enabled: false,
                startup_prewarm: false,
            },
        )
    }

    #[test]
    fn acquire_counts_hits_misses_and_entry_age() {
        recorded::with_recorder(|rec| {
            let pool = test_pool(0, 10);

            // Series exist at zero before any traffic so rate() works.
            rec.observe();
            assert_eq!(rec.counter(ACQUIRE_COUNTER, HIT), 0);
            assert_eq!(rec.counter(ACQUIRE_COUNTER, MISS), 0);

            assert_eq!(pool.try_acquire(), None);
            assert_eq!(pool.try_acquire_where(|_| true), None);
            pool.release(1).unwrap();
            pool.release(2).unwrap();
            assert_eq!(pool.try_acquire_where(|n| *n == 3), None);
            assert_eq!(pool.try_acquire(), Some(1));
            assert_eq!(pool.try_acquire_where(|n| *n == 2), Some(2));
            pool.record_acquire_miss();

            rec.observe();
            assert_eq!(rec.counter(ACQUIRE_COUNTER, HIT), 2);
            assert_eq!(rec.counter(ACQUIRE_COUNTER, MISS), 4);
            // One age sample per handed-out entry, none for misses.
            assert_eq!(rec.histogram_samples(ENTRY_AGE_HISTOGRAM, POOL), 2);
        });
    }

    #[test]
    fn acquire_after_shutdown_counts_a_miss() {
        recorded::with_recorder(|rec| {
            let pool = test_pool(0, 10);
            pool.release(1).unwrap();
            pool.drain_all();
            assert_eq!(pool.try_acquire(), None);

            rec.observe();
            assert_eq!(rec.counter(ACQUIRE_COUNTER, MISS), 1);
            assert_eq!(rec.counter(ACQUIRE_COUNTER, HIT), 0);
        });
    }

    #[test]
    fn gauges_track_ready_and_target() {
        recorded::with_recorder(|rec| {
            let pool = test_pool(2, 8);
            let mut ready_and_target = || {
                rec.observe();
                (rec.gauge(READY_GAUGE, POOL), rec.gauge(TARGET_GAUGE, POOL))
            };

            assert_eq!(ready_and_target(), (0.0, 2.0));

            pool.release(1).unwrap();
            pool.release(2).unwrap();
            assert_eq!(ready_and_target(), (2.0, 2.0));

            // Dropping below the low watermark grows the refill target.
            assert_eq!(pool.try_acquire(), Some(1));
            assert_eq!(ready_and_target(), (1.0, 4.0));
            assert_eq!(pool.try_acquire(), Some(2));
            assert_eq!(ready_and_target(), (0.0, 8.0));

            pool.try_push_bounded(3).unwrap();
            pool.try_push_bounded(4).unwrap();
            assert_eq!(ready_and_target(), (2.0, 8.0));
            assert_eq!(pool.try_drain_one(), Some(4));
            assert_eq!(ready_and_target(), (1.0, 8.0));

            pool.drain_all();
            assert_eq!(ready_and_target(), (0.0, 8.0));
        });
    }

    #[test]
    fn refill_guard_tracks_inflight_outcome_and_duration() {
        recorded::with_recorder(|rec| {
            let pool = test_pool(2, 4);
            let mut inflight_and_outcomes = || {
                rec.observe();
                (
                    rec.gauge(INFLIGHT_REFILLS_GAUGE, POOL),
                    rec.counter(REFILL_COUNTER, REFILL_OK),
                    rec.counter(REFILL_COUNTER, REFILL_FAILED),
                )
            };

            assert_eq!(inflight_and_outcomes(), (0.0, 0, 0));

            let first = pool.begin_refill();
            let second = pool.begin_refill();
            assert_eq!(inflight_and_outcomes(), (2.0, 0, 0));

            first.succeeded();
            assert_eq!(inflight_and_outcomes(), (1.0, 1, 0));

            // A guard dropped without `succeeded` (error path) is a failed refill.
            drop(second);
            assert_eq!(inflight_and_outcomes(), (0.0, 1, 1));
            assert_eq!(rec.histogram_samples(REFILL_DURATION_HISTOGRAM, POOL), 2);
        });
    }

    #[test]
    fn refill_guard_records_the_real_attempt_duration() {
        recorded::with_recorder(|rec| {
            let pool = test_pool(2, 4);

            let guard = pool.begin_refill();
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(guard);

            rec.observe();
            let [duration] = rec.histogram_values(REFILL_DURATION_HISTOGRAM, POOL) else {
                panic!("expected exactly one duration sample");
            };
            assert!(
                *duration >= 0.06,
                "the failed refill should record the time it actually took, got {duration}s"
            );
        });
    }
}
