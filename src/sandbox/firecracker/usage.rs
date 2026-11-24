//! Per-sandbox resource-usage meter handle.
//!
//! Owns the sampling task that reads the sandbox's Firecracker VMM process
//! from `/proc` once per interval and folds the observation into a
//! [`UsageMeter`]. The handle is cheap to keep on the sandbox; the API takes a
//! snapshot from it (after an out-of-band sample, so a read is exact to the
//! moment it was answered).
//!
//! Metering NEVER affects the sandbox lifecycle: a failed read is recorded as
//! a missed sample and retried on the next tick; the task holds no sandbox
//! lock and is aborted on pause/terminate.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use nix::unistd::Pid;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use super::generation_ledger::{node_generation_ledger, GenerationLedger};
use super::memory_controller::MemoryStatusHandle;
use super::sandbox::usage_from_snapshot;
use super::usage_meter::{
    reserve_lost_generation, sample_process, RealProcSource, SystemMeterClock, UsageMeter,
    UsageMeterCheckpoint, UsageSnapshot, MAX_INTERVAL_MS, MIN_INTERVAL_MS,
};
use crate::cfg::ConfigManager;
use crate::sandbox::{HostMetricReading, HostMetricSource, SandboxUsage};
use crate::types::SandboxId;

const MIN_INTERVAL: Duration = Duration::from_millis(MIN_INTERVAL_MS);
const MAX_INTERVAL: Duration = Duration::from_millis(MAX_INTERVAL_MS);

/// Cloneable read handle on a sandbox's usage meter.
///
/// It shares the meter's own mutex with the sampler (held only for one
/// sample), never the sandbox lock: a sandbox busy pausing or snapshotting
/// still answers a usage read. The registry in this module publishes one per
/// running sandbox, and the metrics collector takes host readings through the
/// same handle.
#[derive(Clone)]
pub(crate) struct HostMeterHandle {
    state: Arc<Mutex<UsageMeter>>,
}

impl HostMetricSource for HostMeterHandle {
    fn take_host_reading(&self) -> Option<HostMetricReading> {
        let mut meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Some(meter.take_host_reading())
    }
}

pub(crate) struct SandboxUsageMeter {
    state: Arc<Mutex<UsageMeter>>,
    task: Option<JoinHandle<()>>,
}

/// What a newly spawned meter continues its counters from.
pub(crate) enum MeterStart<'a> {
    /// A brand-new sandbox: counters start at zero in generation 1.
    Fresh,
    /// Counters frozen when the sandbox was paused.
    Checkpoint(&'a UsageMeterCheckpoint),
    /// The sandbox resumed, but no usable counters came with it (the paused
    /// record predates them, or metering was off when it was written). The
    /// prior generation is unknown, so the new meter takes a strictly newer
    /// value from the durable high-water mark, or refuses to start when even
    /// that evidence is gone.
    LostCounters,
}

// ───────────────────────────── registry ─────────────────────────────

/// Everything a usage read needs, published to [`SOURCES`].
///
/// A read through this source takes the meter's own mutex, never the sandbox
/// lock: a sandbox that is pausing, snapshotting, or forking can hold its
/// sandbox lock for seconds, and the batch route must keep serving every
/// other tenant meanwhile.
pub(crate) struct UsageReadSource {
    id: SandboxId,
    state: Mutex<UsageReadState>,
}

struct UsageReadState {
    meter: Option<HostMeterHandle>,
    vcpu_count: u32,
    mem_size_mib: u32,
    memory: Option<MemoryStatusHandle>,
}

impl UsageReadSource {
    pub(crate) fn new(id: SandboxId, vcpu_count: u32, mem_size_mib: u32) -> Self {
        Self {
            id,
            state: Mutex::new(UsageReadState {
                meter: None,
                vcpu_count,
                mem_size_mib,
                memory: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, UsageReadState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Attaches or clears the live meter. `None` while the sandbox is paused
    /// or its meter could not start: a stale reading is never served as live.
    pub(crate) fn set_meter(&self, meter: Option<HostMeterHandle>) {
        self.lock().meter = meter;
    }

    pub(crate) fn set_shape(&self, vcpu_count: u32, mem_size_mib: u32) {
        let mut state = self.lock();
        state.vcpu_count = vcpu_count;
        state.mem_size_mib = mem_size_mib;
    }

    pub(crate) fn set_memory(&self, memory: Option<MemoryStatusHandle>) {
        self.lock().memory = memory;
    }

    /// One full wire reading, or `None` when no live meter is attached.
    pub(crate) fn snapshot(&self) -> Option<SandboxUsage> {
        let (meter, vcpu_count, mem_size_mib, memory) = {
            let state = self.lock();
            (
                state.meter.clone(),
                state.vcpu_count,
                state.mem_size_mib,
                state.memory.clone(),
            )
        };
        let snapshot = meter?.snapshot();
        Some(usage_from_snapshot(
            self.id,
            vcpu_count,
            mem_size_mib,
            snapshot,
            memory.as_ref().map(MemoryStatusHandle::status),
        ))
    }

    /// Live VMM memory reading for the sandbox-detail route, or `None` when
    /// no live meter is attached (paused, unmetered, or a failed attach).
    /// Takes a fresh sample through the meter's own mutex like `snapshot`.
    pub(crate) fn vmm_memory(&self) -> Option<crate::sandbox::SandboxVmmMemory> {
        let (meter, mem_size_mib) = {
            let state = self.lock();
            (state.meter.clone(), state.mem_size_mib)
        };
        let snapshot = meter?.snapshot();
        Some(crate::sandbox::SandboxVmmMemory {
            vmm_rss_bytes: snapshot
                .memory
                .resident_bytes
                .saturating_sub(snapshot.memory.swap_bytes),
            guest_memory_bytes: u64::from(mem_size_mib) * 1024 * 1024,
        })
    }
}

struct RegisteredSource {
    token: u64,
    source: Arc<UsageReadSource>,
}

static SOURCES: LazyLock<Mutex<HashMap<SandboxId, RegisteredSource>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Removes its registry entry on drop. Held by the sandbox backend, so a
/// deleted sandbox can never leave a source behind.
pub(crate) struct UsageSourceRegistration {
    id: SandboxId,
    token: u64,
}

impl Drop for UsageSourceRegistration {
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

/// Publishes `source` for `id`. Re-registering the same id replaces the
/// previous entry; the older registration's drop is a no-op.
pub(crate) fn register_usage_source(
    id: SandboxId,
    source: Arc<UsageReadSource>,
) -> UsageSourceRegistration {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    SOURCES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(id, RegisteredSource { token, source });
    UsageSourceRegistration { id, token }
}

/// The usage source registered for `id`, if its sandbox is still alive.
/// Cloning is cheap and never takes the sandbox/backend lock.
pub(crate) fn usage_source(id: SandboxId) -> Option<Arc<UsageReadSource>> {
    SOURCES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&id)
        .map(|entry| Arc::clone(&entry.source))
}

/// Allocate and durably record a lost-counter generation.
///
/// The read-reserve-record sequence runs under one process-wide lock so the
/// durable high-water mark only ever moves forward, even when several
/// sandboxes lose their counters concurrently. If the value cannot be made
/// durable the meter is not started: reporting a generation the ledger lost
/// could be lower than the consumer's stored value and all of the new meter's
/// readings would be dropped as stale.
fn allocate_durable_generation(
    prior_generation: Option<u64>,
    ledger: Option<&dyn GenerationLedger>,
) -> Option<u64> {
    static ALLOCATION_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ALLOCATION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(ledger) = ledger else {
        tracing::error!(
            "usage generation ledger is unavailable; refusing to start a meter whose generation may be lower than the consumer's"
        );
        return None;
    };
    let durable_last = ledger.last();
    let Some(generation) = reserve_lost_generation(prior_generation, durable_last) else {
        tracing::error!(
            ?prior_generation,
            ?durable_last,
            "no readable checkpoint generation and no durable high-water mark prove the next generation outranks the consumer's; refusing to start the meter"
        );
        return None;
    };
    if !ledger.record(generation) {
        tracing::error!(
            generation,
            "usage generation ledger could not persist the new generation; refusing to report it"
        );
        return None;
    }
    Some(generation)
}

impl HostMeterHandle {
    /// Snapshot for a read. Takes an out-of-band sample first when the
    /// meter is running, so the answer reflects the moment it was produced
    /// rather than the last periodic tick.
    pub(crate) fn snapshot(&self) -> UsageSnapshot {
        sample_now(&self.state);
        let meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        meter.snapshot(Instant::now())
    }
}

impl SandboxUsageMeter {
    /// The configured sampling interval, clamped to the supported range.
    /// Restored meters use this instead of whatever an older record saved, so
    /// degraded-sample detection matches the ticker that really drives them.
    pub(crate) fn configured_interval() -> Duration {
        let metering = ConfigManager::global_config().usage_metering.clone();
        Duration::from_millis(metering.interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS))
    }

    /// Read handle shared by the usage registry and the metrics collector.
    /// It reads through the meter's own mutex, never the sandbox lock.
    pub(crate) fn host_handle(&self) -> HostMeterHandle {
        HostMeterHandle {
            state: Arc::clone(&self.state),
        }
    }

    /// Start metering `pid` for `sandbox_id`. Returns `None` when the process
    /// is already gone or `/proc` is unreadable — a sandbox without a meter
    /// reports no usage rather than a fabricated zero.
    ///
    /// A meter that has to start over because its saved counters are gone
    /// always reports a strictly newer generation — greater than the
    /// checkpoint's own generation when one could be read, and greater than
    /// any generation this node process already allocated otherwise — so a
    /// consumer that drops lower generations never mistakes the restart for
    /// stale data.
    pub(crate) fn spawn(
        sandbox_id: SandboxId,
        pid: Pid,
        interval: Duration,
        start: MeterStart<'_>,
    ) -> Option<Self> {
        Self::spawn_with_ledger(sandbox_id, pid, interval, start, node_generation_ledger())
    }

    /// Spawn with an explicit durable ledger. Tests use this to prove that a
    /// restart cannot hand out a value below the stored high-water mark.
    pub(crate) fn spawn_with_ledger(
        sandbox_id: SandboxId,
        pid: Pid,
        interval: Duration,
        start: MeterStart<'_>,
        ledger: Option<&dyn GenerationLedger>,
    ) -> Option<Self> {
        let interval = interval.clamp(MIN_INTERVAL, MAX_INTERVAL);
        let clock = SystemMeterClock;
        let first = sample_process(&RealProcSource, &clock, pid, None).ok()?;
        let mut meter = match start {
            MeterStart::Fresh => UsageMeter::new(interval, pid, first),
            MeterStart::Checkpoint(checkpoint) => {
                match UsageMeter::restore_from_checkpoint(checkpoint, interval) {
                    Ok(meter) => meter,
                    Err(error) => {
                        tracing::warn!(
                            %sandbox_id,
                            %error,
                            generation = checkpoint.meter_generation,
                            "usage checkpoint is unreadable; restarting counters in the next meter generation"
                        );
                        let generation =
                            allocate_durable_generation(Some(checkpoint.meter_generation), ledger)?;
                        UsageMeter::reinitialize_after_crash(interval, pid, first, generation)
                    }
                }
            }
            MeterStart::LostCounters => {
                tracing::warn!(
                    %sandbox_id,
                    "saved usage counters are missing; restarting counters in a new meter generation"
                );
                let generation = allocate_durable_generation(None, ledger)?;
                UsageMeter::reinitialize_after_crash(interval, pid, first, generation)
            }
        };
        // A restored meter has no registered process: attach this incarnation.
        meter.resume_new_process(pid, first);
        let state = Arc::new(Mutex::new(meter));

        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            // The first tick is immediate; skip it, the constructor already
            // took the baseline sample.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let clock = SystemMeterClock;
                let (pid, starttime) = {
                    let meter = task_state.lock().unwrap_or_else(|error| error.into_inner());
                    (meter.current_pid(), meter.current_starttime_ticks())
                };
                let Some(pid) = pid else {
                    continue;
                };
                let outcome = sample_process(&RealProcSource, &clock, pid, starttime);
                let mut meter = task_state.lock().unwrap_or_else(|error| error.into_inner());
                match outcome {
                    Ok(sample) => meter.observe(sample, true),
                    Err(error) => {
                        tracing::debug!(%sandbox_id, %error, "usage sample failed; holding");
                        meter.observe_failed(Instant::now());
                    }
                }
            }
        });

        Some(Self {
            state,
            task: Some(task),
        })
    }

    /// Snapshot for a read. Takes an out-of-band sample first when the
    /// sandbox is running, so `GET .../usage` reflects the moment it
    /// answered rather than the last tick.
    pub(crate) fn snapshot(&self) -> UsageSnapshot {
        sample_now(&self.state);
        let meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        meter.snapshot(Instant::now())
    }

    /// Stop sampling and freeze the counters for a pause. The returned
    /// checkpoint is persisted with the paused sandbox so a later resume
    /// continues the same cumulative counters.
    pub(crate) fn finalize_for_pause(&mut self) -> UsageMeterCheckpoint {
        self.stop_task();
        let clock = SystemMeterClock;
        let (pid, starttime) = self.current_process();
        let final_sample = pid.and_then(|pid| {
            sample_process(&RealProcSource, &clock, pid, starttime)
                .map_err(|error| tracing::debug!(%error, "final usage sample failed"))
                .ok()
        });
        let mut meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        meter.finalize_for_pause(final_sample, Instant::now());
        meter.checkpoint(Instant::now())
    }

    /// Stop sampling and freeze the counters for a terminal state (delete,
    /// stop, expiry). Kept as a tombstone by the caller.
    pub(crate) fn finalize_for_terminate(&mut self) -> UsageMeterCheckpoint {
        self.stop_task();
        let clock = SystemMeterClock;
        let (pid, starttime) = self.current_process();
        let final_sample = pid.and_then(|pid| {
            sample_process(&RealProcSource, &clock, pid, starttime)
                .map_err(|error| tracing::debug!(%error, "final usage sample failed"))
                .ok()
        });
        let mut meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        meter.finalize_for_terminate(final_sample, Instant::now(), std::time::SystemTime::now());
        meter.checkpoint(Instant::now())
    }

    fn current_process(&self) -> (Option<Pid>, Option<u64>) {
        let meter = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (meter.current_pid(), meter.current_starttime_ticks())
    }

    fn stop_task(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Take one sample right now, without waiting for the ticker. Shared by the
/// meter handle and the registry handle: both answer from the meter's own
/// mutex, never the sandbox lock.
fn sample_now(state: &Mutex<UsageMeter>) {
    let clock = SystemMeterClock;
    let (pid, starttime, running) = {
        let meter = state.lock().unwrap_or_else(|error| error.into_inner());
        (
            meter.current_pid(),
            meter.current_starttime_ticks(),
            meter.state() == super::usage_meter::MeterLifecycleState::Running,
        )
    };
    if !running {
        return;
    }
    let Some(pid) = pid else { return };
    let outcome = sample_process(&RealProcSource, &clock, pid, starttime);
    let mut meter = state.lock().unwrap_or_else(|error| error.into_inner());
    match outcome {
        Ok(sample) => meter.observe(sample, false),
        Err(error) => {
            tracing::debug!(%error, "out-of-band usage sample failed");
            meter.observe_failed(Instant::now());
        }
    }
}

impl Drop for SandboxUsageMeter {
    fn drop(&mut self) {
        self.stop_task();
    }
}

#[cfg(test)]
mod tests {
    //! Real-/proc checks: the meter must agree with the kernel, not just with a
    //! fake. These run on Linux only (the sandbox target) and are cheap.

    use super::*;
    use crate::sandbox::firecracker::usage_meter::{
        sample_process, MeterLifecycleState, ProcSample, MAX_REPORTABLE_GENERATION, METER_VERSION,
    };

    fn pid_of(child: &std::process::Child) -> Pid {
        Pid::from_raw(child.id() as i32)
    }

    /// A CPU-bound child's metered CPU time tracks real elapsed time, within
    /// the kernel's tick granularity plus scheduler noise.
    #[test]
    fn cpu_time_tracks_a_real_busy_process() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("i=0; while :; do i=$((i+1)); done")
            .spawn()
            .expect("spawn busy loop");
        let pid = pid_of(&child);
        let clock = SystemMeterClock;
        let first = sample_process(&RealProcSource, &clock, pid, None).expect("first sample");
        let mut meter = UsageMeter::new(Duration::from_millis(100), pid, first);
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(100));
            let sample = sample_process(
                &RealProcSource,
                &clock,
                pid,
                meter.current_starttime_ticks(),
            );
            let Ok(sample) = sample else {
                // Never leave the busy loop behind, even on failure.
                let _ = child.kill();
                let _ = child.wait();
                panic!("sample failed while metering a live process");
            };
            meter.observe(sample, true);
        }
        let elapsed_usec = start.elapsed().as_micros() as u64;
        let snapshot = meter.snapshot(std::time::Instant::now());
        // The child is an infinite loop: it must be terminated or the test
        // (and the machine) hangs forever.
        let _ = child.kill();
        let _ = child.wait();
        // A shell busy-loop burns roughly a full core; allow generous slack for
        // a loaded host, but a zero or double-counted meter fails loudly.
        assert!(
            snapshot.cpu.usage_usec > elapsed_usec / 3,
            "metered {}us of CPU over {}us elapsed",
            snapshot.cpu.usage_usec,
            elapsed_usec
        );
        assert!(
            snapshot.cpu.usage_usec < elapsed_usec * 3,
            "metered {}us of CPU over {}us elapsed",
            snapshot.cpu.usage_usec,
            elapsed_usec
        );
    }

    /// Resident bytes rise when the process really allocates, and the two
    /// integrals differ from the gauge exactly as specified.
    #[test]
    fn resident_memory_tracks_a_real_allocation() {
        // Hold 128 MiB of anonymous memory for two seconds.
        let mut child = std::process::Command::new("python3")
            .arg("-c")
            .arg("import time\nb = bytearray(128 * 1024 * 1024)\nfor i in range(0, len(b), 4096): b[i] = 1\ntime.sleep(2)")
            .spawn()
            .expect("spawn allocation");
        let pid = pid_of(&child);
        let clock = SystemMeterClock;
        // Wait for the allocation to land (interpreter startup + touch).
        let mut first = None;
        for _ in 0..60 {
            if let Ok(sample) = sample_process(
                &RealProcSource,
                &clock,
                pid,
                first.map(|s: ProcSample| s.starttime_ticks),
            ) {
                if sample.resident_bytes > 64 * 1024 * 1024 {
                    first = Some(sample);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let first = first.expect("child should reach its allocation");
        let mut meter = UsageMeter::new(Duration::from_millis(100), pid, first);
        std::thread::sleep(Duration::from_millis(500));
        let sample = sample_process(
            &RealProcSource,
            &clock,
            pid,
            meter.current_starttime_ticks(),
        )
        .expect("second sample");
        meter.observe(sample, true);
        let snapshot = meter.snapshot(std::time::Instant::now());
        let _ = child.wait();
        assert!(
            snapshot.memory.resident_bytes >= 128 * 1024 * 1024,
            "resident {} bytes did not include the 128 MiB allocation",
            snapshot.memory.resident_bytes
        );
        assert!(
            snapshot.memory.private_byte_seconds <= snapshot.memory.resident_byte_seconds,
            "private integral must never exceed the resident integral"
        );
        assert!(
            snapshot.memory.peak_resident_bytes >= snapshot.memory.resident_bytes,
            "peak must never be below the current gauge"
        );
    }

    fn checkpoint_with(generation: u64, resident_byte_micros: &str) -> UsageMeterCheckpoint {
        let now = std::time::SystemTime::now();
        UsageMeterCheckpoint {
            meter_version: METER_VERSION,
            meter_generation: generation,
            state: MeterLifecycleState::Running,
            started_at: now,
            sampled_at: Some(now),
            terminated_at: None,
            running_ms: 0,
            user_usec: 0,
            system_usec: 0,
            guest_usec: 0,
            resident_byte_micros: resident_byte_micros.to_string(),
            private_byte_micros: "0".to_string(),
            peak_resident_bytes: 0,
            high_water_bytes: 0,
            sampling_samples: 0,
            sampling_failed_samples: 0,
            sampling_late_samples: 0,
            sampling_max_gap_ms: 0,
            sampling_degraded: false,
            interval_ms: 100,
        }
    }

    /// Spawn a meter for a live child process, which `/proc` can really read.
    fn spawn_for(child: &std::process::Child, start: MeterStart<'_>) -> SandboxUsageMeter {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        runtime
            .block_on(async {
                SandboxUsageMeter::spawn(
                    SandboxId::new(),
                    pid_of(child),
                    Duration::from_millis(100),
                    start,
                )
            })
            .expect("meter starts on a live process")
    }

    fn spawn_with_ledger_for(
        child: &std::process::Child,
        start: MeterStart<'_>,
        ledger: Option<&dyn crate::sandbox::firecracker::generation_ledger::GenerationLedger>,
    ) -> SandboxUsageMeter {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        runtime
            .block_on(async {
                SandboxUsageMeter::spawn_with_ledger(
                    SandboxId::new(),
                    pid_of(child),
                    Duration::from_millis(100),
                    start,
                    ledger,
                )
            })
            .expect("meter starts on a live process")
    }

    /// A checkpoint that cannot be restored must not look like the meter it
    /// was meant to continue: counters restart at zero, and the generation
    /// advances so a consumer can see the discontinuity.
    #[test]
    fn unreadable_checkpoint_bumps_the_generation_and_restarts_counters() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let mut checkpoint = checkpoint_with(7, "not-a-number");
        checkpoint.user_usec = 9_000_000;
        checkpoint.system_usec = 1_000_000;

        let meter = spawn_for(&child, MeterStart::Checkpoint(&checkpoint));
        let snapshot = meter.snapshot();
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            snapshot.meter_generation > checkpoint.meter_generation,
            "a lost checkpoint must be reported as a strictly newer generation, got {} after {}",
            snapshot.meter_generation,
            checkpoint.meter_generation
        );
        assert!(
            snapshot.cpu.usage_usec < 100_000,
            "counters must restart at zero, got {}us",
            snapshot.cpu.usage_usec
        );
        assert!(
            snapshot.memory.resident_byte_seconds < 1_000_000,
            "memory integral must restart at zero, got {}",
            snapshot.memory.resident_byte_seconds
        );
    }

    /// A restorable checkpoint continues both the counters and the generation:
    /// pause/resume must never look like a reset.
    #[test]
    fn restorable_checkpoint_keeps_its_generation_and_counters() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let mut checkpoint = checkpoint_with(7, "0");
        checkpoint.user_usec = 9_000_000;

        let meter = spawn_for(&child, MeterStart::Checkpoint(&checkpoint));
        let snapshot = meter.snapshot();
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(snapshot.meter_generation, checkpoint.meter_generation);
        assert!(
            snapshot.cpu.usage_usec >= 9_000_000,
            "restored counters must survive, got {}us",
            snapshot.cpu.usage_usec
        );
    }

    /// A resume whose record carries no counters at all cannot know what its
    /// consumers last saw; it reports the durable high-water mark + 1 rather
    /// than reusing a value.
    #[test]
    fn resume_without_counters_reports_a_new_generation() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");

        let meter = spawn_for(&child, MeterStart::LostCounters);
        let snapshot = meter.snapshot();
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            snapshot.meter_generation > 1,
            "a lost meter must not look fresh, got {}",
            snapshot.meter_generation
        );
        assert!(
            snapshot.meter_generation <= MAX_REPORTABLE_GENERATION,
            "the signed-int64 wire contract must carry the generation, got {}",
            snapshot.meter_generation
        );
        assert!(
            snapshot.cpu.usage_usec < 100_000,
            "a lost meter restarts from zero, got {}us",
            snapshot.cpu.usage_usec
        );
    }

    /// Every lost-counter restart through the real spawn path is strictly
    /// greater than the previous one, so a consumer that keeps the highest
    /// generation never drops a later meter as stale.
    #[test]
    fn consecutive_lost_counter_spawns_report_increasing_generations() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");

        let first = spawn_for(&child, MeterStart::LostCounters)
            .snapshot()
            .meter_generation;
        let second = spawn_for(&child, MeterStart::LostCounters)
            .snapshot()
            .meter_generation;
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            second > first,
            "two lost-counter restarts must be strictly increasing: {first} then {second}"
        );
        assert!(second <= MAX_REPORTABLE_GENERATION);
    }

    /// A restart must outrank the durable high-water mark even when the wall
    /// clock would say otherwise, and the new value must be durable before the
    /// meter reports it.
    #[test]
    fn spawn_outranks_the_durable_high_water_mark() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let seed = 1_900_000_000_000_000u64;
        let ledger =
            crate::sandbox::firecracker::generation_ledger::MemoryGenerationLedger::with_last(seed);

        let first = spawn_with_ledger_for(&child, MeterStart::LostCounters, Some(&ledger))
            .snapshot()
            .meter_generation;
        assert!(
            first > seed,
            "a restarted meter must outrank the durable high-water mark: {seed} then {first}"
        );
        assert_eq!(
            ledger.last(),
            Some(first),
            "the allocated generation must be recorded before it is reported"
        );

        // A second loss (as after another restart) must keep increasing.
        let second = spawn_with_ledger_for(&child, MeterStart::LostCounters, Some(&ledger))
            .snapshot()
            .meter_generation;
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            second > first,
            "later loss must increase: {first} then {second}"
        );
        assert_eq!(ledger.last(), Some(second));
    }

    /// A recreated/empty ledger plus a lost checkpoint has no ordering
    /// evidence at all, so the meter must fail closed rather than guess from
    /// the wall clock.
    #[test]
    fn spawn_fails_closed_when_the_ledger_was_recreated_and_no_prior_generation_survived() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let empty =
            crate::sandbox::firecracker::generation_ledger::MemoryGenerationLedger::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        let meter = runtime.block_on(async {
            SandboxUsageMeter::spawn_with_ledger(
                SandboxId::new(),
                pid_of(&child),
                Duration::from_millis(100),
                MeterStart::LostCounters,
                Some(&empty),
            )
        });
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            meter.is_none(),
            "an empty/recreated ledger with no prior checkpoint generation must fail closed"
        );
    }

    /// No ledger means no proof of ordering, so the meter must not start and
    /// the sandbox reports missing instead of a possibly-lower generation.
    #[test]
    fn spawn_refuses_to_report_a_generation_it_cannot_record() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        let meter = runtime.block_on(async {
            SandboxUsageMeter::spawn_with_ledger(
                SandboxId::new(),
                pid_of(&child),
                Duration::from_millis(100),
                MeterStart::LostCounters,
                None,
            )
        });
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            meter.is_none(),
            "without a durable ledger the meter must fail closed"
        );
    }

    /// A rejected checkpoint (here: a schema version this build cannot read)
    /// restarts at a new generation instead of trusting its counters.
    #[test]
    fn rejected_checkpoint_spawns_at_a_new_generation() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn sleeper");
        let mut checkpoint = checkpoint_with(7, "0");
        checkpoint.meter_version = METER_VERSION + 1;
        checkpoint.user_usec = 9_000_000;

        let meter = spawn_for(&child, MeterStart::Checkpoint(&checkpoint));
        let snapshot = meter.snapshot();
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            snapshot.meter_generation > checkpoint.meter_generation,
            "a rejected checkpoint must be reported as a strictly newer generation"
        );
        assert!(
            snapshot.cpu.usage_usec < 100_000,
            "counters must restart at zero, got {}us",
            snapshot.cpu.usage_usec
        );
    }
    fn kernel_vmrss(pid: Pid) -> u64 {
        let status =
            std::fs::read_to_string(format!("/proc/{}/status", pid.as_raw())).expect("read status");
        status
            .lines()
            .find_map(|line| {
                line.strip_prefix("VmRSS:")
                    .and_then(|rest| rest.trim().trim_end_matches(" kB").parse::<u64>().ok())
            })
            .expect("VmRSS in status")
            * 1024
    }

    /// Two concurrently registered sandboxes with different live processes
    /// each report their own pid's RSS — attribution never crosses.
    #[test]
    fn vmm_memory_reports_each_sandbox_its_own_process() {
        let mut child_a = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .expect("spawn first sleeper");
        let mut child_b = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .expect("spawn second sleeper");
        let id_a = SandboxId::new();
        let id_b = SandboxId::new();
        let meter_a = spawn_for(&child_a, MeterStart::Fresh);
        let meter_b = spawn_for(&child_b, MeterStart::Fresh);
        let source_a = UsageReadSource::new(id_a, 2, 512);
        source_a.set_meter(Some(meter_a.host_handle()));
        let source_b = UsageReadSource::new(id_b, 2, 2048);
        source_b.set_meter(Some(meter_b.host_handle()));

        // `sh` is still forking `sleep` at spawn, so its RSS moves once; each
        // vmm_memory() call takes a fresh /proc sample, so keep sampling
        // until each sandbox's reading agrees with the kernel's view of its
        // own pid. Attribution, not a byte-exact clock.
        let jitter = 64 * 1024;
        let mut reading_a = None;
        let mut reading_b = None;
        for _ in 0..20 {
            let a = source_a.vmm_memory().expect("sandbox A reports");
            let b = source_b.vmm_memory().expect("sandbox B reports");
            if a.vmm_rss_bytes.abs_diff(kernel_vmrss(pid_of(&child_a))) <= jitter {
                reading_a = Some(a);
            }
            if b.vmm_rss_bytes.abs_diff(kernel_vmrss(pid_of(&child_b))) <= jitter {
                reading_b = Some(b);
            }
            if reading_a.is_some() && reading_b.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let reading_a = reading_a.expect("sandbox A's reading matches its own pid's RSS");
        let reading_b = reading_b.expect("sandbox B's reading matches its own pid's RSS");
        let _ = child_a.kill();
        let _ = child_a.wait();
        let _ = child_b.kill();
        let _ = child_b.wait();

        assert_eq!(reading_a.guest_memory_bytes, 512 * 1024 * 1024);
        assert_eq!(reading_b.guest_memory_bytes, 2048 * 1024 * 1024);
        assert!(
            reading_a.vmm_rss_bytes > 0 && reading_b.vmm_rss_bytes > 0,
            "a running sandbox reports a nonzero VMM RSS"
        );
    }

    /// A registered source with no live meter (paused, or a failed attach)
    /// reports no reading rather than a stale one.
    #[test]
    fn vmm_memory_is_none_without_a_live_meter() {
        let source = UsageReadSource::new(SandboxId::new(), 2, 512);
        assert!(source.vmm_memory().is_none());
    }
}
