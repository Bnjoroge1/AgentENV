//! Per-sandbox live memory rightsizing via the virtio-balloon device.
//!
//! The controller owns a dedicated Firecracker API client (the socket is
//! stateless, so no sandbox lock is needed) and evaluates the guest's balloon
//! statistics once per `stats_interval_s`. It keeps guest-available memory
//! inside a band:
//!
//! - `available > high_watermark` → inflate the balloon, returning memory to
//!   the host. Inflation is capped at `inflate_step_mib` per tick AND by a
//!   rolling `max_reclaim_mib_per_minute` cap, so a guest that just freed a
//!   large chunk is reclaimed gradually rather than hit with an instantaneous
//!   shrink that would induce the very pressure we avoid.
//! - `available < low_watermark`, or Firecracker reports growing `oom_kill`
//!   / `alloc_stall` counters → deflate the balloon by the full deficit
//!   immediately, and hold off inflating again for `pressure_cooldown_ticks`.
//!   Giving memory back to the guest is always safe, so there is no step cap
//!   on deflation.
//!
//! # Default OFF, two modes
//!
//! `memory_autoscaling.enabled = false` by default: the controller still runs
//! a statistics-only loop so `memoryStatus` and the sandbox metrics endpoint
//! stay populated, but it runs in `observe` semantics and never issues
//! `PATCH /balloon`. When enabled, `mode = "observe"` computes every decision
//! but never issues the PATCH — the production shadow mode operators run
//! first to validate the controller's behavior before trusting it with
//! `mode = "enforce"`.
//!
//! # Safety properties
//!
//! - The balloon target is always clamped to `[0, total - min_usable]` in
//!   `Auto` policy (both `Enforce` and `Observe` compute this floor the same
//!   way), so the controller can never starve the guest below its configured
//!   floor no matter what the guest reports.
//! - Steps are computed from `actual_mib` (what the guest driver reports it
//!   holds), not from the last requested target, so a guest that refuses to
//!   inflate cannot cause runaway targets.
//! - `deflate_on_oom` stays armed as the guest's own relief valve, in both
//!   `Auto` and `Manual` policy — `Manual` is advisory, not a safety override.
//! - Stale stats (no fresher than `2x stats_interval_s`) hold position
//!   instead of acting; stats stale beyond `4x stats_interval_s` trigger a
//!   full deflate. The controller never inflates on stale data.
//! - A guest that deflated on OOM is re-asserted: the controller does not
//!   suppress a PATCH merely because `last_target == new_target` when the
//!   guest-reported `actual_mib` has diverged from it by more than a small
//!   threshold.
//! - Legacy snapshots baked before the statistics queue existed cannot turn
//!   it on post-boot (Firecracker rejects the PATCH); `Auto`/`Observe`
//!   degrade to inert with one warn log, `Manual` still works, and status
//!   reports `statsAvailable = false`.
//! - A guest that reports garbage stats can only lose its own memory; host
//!   accounting is unaffected because the balloon only ever *removes* pages
//!   from the guest.
//! - `uffd_backed` VMs (none in production today — the restore path used is
//!   file-backed, see `docs/src/concepts/usage-metering.md`) never receive an
//!   inflate request: Firecracker's UFFD fault handler removes pages with
//!   `MADV_DONTNEED` on inflate, which risks re-serving stale snapshot pages
//!   if the handler is not perfectly synchronized. The guard is defense in
//!   depth against that risk reappearing if a UFFD restore path is ever
//!   wired up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use firecracker_client::models::{BalloonStats, BalloonStatsUpdate, BalloonUpdate};
use hyper::Method;
use std::sync::Mutex;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{self, MissedTickBehavior};
use tracing::{debug, warn};

use super::socket::UnixSocketClient;
use crate::cfg::MemoryAutoscalingConfig;
use crate::sandbox::backend::{MemoryControllerMode, SandboxMemoryPolicy, SandboxMemoryStatus};
use crate::sandbox::{GuestMemoryReading, GuestMemorySource};
use crate::types::SandboxId;

/// Minimum divergence between the guest-reported `actual_mib` and the last
/// requested target before the controller re-asserts a PATCH even though the
/// target itself hasn't changed (e.g. the guest deflated on its own OOM
/// relief valve and needs to be told the target again).
const ACTUAL_DIVERGENCE_REASSERT_THRESHOLD_MIB: u32 = 32;

/// Rolling window length for the reclaim-per-minute cap.
const RECLAIM_WINDOW: Duration = Duration::from_secs(60);

/// Tracks `oom_kill`/`alloc_stall` growth across ticks so a single stats
/// sample with nonzero counters (which may simply be historical, from before
/// this controller started watching) doesn't fire a false pressure event.
#[derive(Clone, Copy, Debug, Default)]
struct PressureTracker {
    last_oom_kill: Option<i64>,
    last_alloc_stall: Option<i64>,
}

impl PressureTracker {
    /// Returns `true` if either counter grew since the last observation.
    fn observe_and_check_growth(&mut self, stats: &BalloonStats) -> bool {
        let oom = stats.oom_kill.unwrap_or(0);
        let stall = stats.alloc_stall.unwrap_or(0);
        let grew = self.last_oom_kill.is_some_and(|prev| oom > prev)
            || self.last_alloc_stall.is_some_and(|prev| stall > prev);
        self.last_oom_kill = Some(oom);
        self.last_alloc_stall = Some(stall);
        grew
    }
}

/// Caps total inflate volume to `max_reclaim_mib_per_minute` using a simple
/// rolling window (reset when the window elapses, rather than a sliding
/// log) — adequate for a coarse safety cap evaluated once per tick.
struct ReclaimRateLimiter {
    window_start: Instant,
    reclaimed_mib_this_window: u32,
}

impl ReclaimRateLimiter {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            reclaimed_mib_this_window: 0,
        }
    }

    /// Caps `desired_step_mib` so the rolling-minute reclaim total never
    /// exceeds `cap_mib_per_minute`. `cap_mib_per_minute == 0` disables the
    /// cap (unbounded reclaim, within the per-tick `inflate_step_mib`).
    fn cap_step(&mut self, desired_step_mib: u32, cap_mib_per_minute: u32, now: Instant) -> u32 {
        if cap_mib_per_minute == 0 {
            return desired_step_mib;
        }
        if now.saturating_duration_since(self.window_start) >= RECLAIM_WINDOW {
            self.window_start = now;
            self.reclaimed_mib_this_window = 0;
        }
        let remaining = cap_mib_per_minute.saturating_sub(self.reclaimed_mib_this_window);
        let step = desired_step_mib.min(remaining);
        self.reclaimed_mib_this_window = self.reclaimed_mib_this_window.saturating_add(step);
        step
    }
}

/// Shared state between the sandbox handle and the controller task.
struct ControllerState {
    policy: SandboxMemoryPolicy,
    /// Operating mode this controller was started with.
    mode: MemoryControllerMode,
    /// Last `amount_mib` actually PATCHed to Firecracker. `None` until the
    /// first PATCH. Only meaningful in `Enforce` mode.
    last_target_mib: Option<u32>,
    /// What the controller currently computes as the target, regardless of
    /// mode — the only forward-looking signal `Observe` mode exposes.
    observed_target_mib: u32,
    /// Latest guest-reported stats, when the stats queue is live.
    stats: Option<BalloonStats>,
    /// Guest used memory (`total_memory - available_memory`) from the latest
    /// stats, and the largest value since the last metrics read.
    used_peak_bytes: u64,
    /// Monotonic receive time of `stats`, for staleness checks.
    stats_received_at: Option<Instant>,
    /// Statistics refresh interval; a sample older than twice this is stale.
    stats_interval: Duration,
    /// `false` once we learn the VM's balloon has no stats queue (legacy
    /// snapshot baked before stats existed).
    stats_supported: bool,
    pressure: PressureTracker,
    reclaim_limiter: ReclaimRateLimiter,
    /// Ticks remaining during which inflation is suppressed after a
    /// pressure-triggered deflate.
    cooldown_ticks_remaining: u32,
    last_error: Option<String>,
}

/// Handle owned by `FirecrackerSandbox`; aborts the task on drop. Callers
/// MUST stop this (drop it) before pause/snapshot/delete begins and spawn a
/// fresh one only after resume completes — no PATCH may race a snapshot.
pub(crate) struct MemoryController {
    state: Arc<Mutex<ControllerState>>,
    notify: Arc<Notify>,
    task: JoinHandle<()>,
}

impl MemoryController {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(
        sandbox_id: SandboxId,
        client: UnixSocketClient,
        total_mib: u32,
        policy: SandboxMemoryPolicy,
        config: MemoryAutoscalingConfig,
        mode: MemoryControllerMode,
        uffd_backed: bool,
    ) -> Self {
        let now = Instant::now();
        let stats_interval = Duration::from_secs(config.stats_interval_s.max(1));
        let state = Arc::new(Mutex::new(ControllerState {
            policy,
            mode,
            last_target_mib: None,
            observed_target_mib: 0,
            stats: None,
            used_peak_bytes: 0,
            stats_received_at: None,
            stats_interval,
            stats_supported: true,
            pressure: PressureTracker::default(),
            reclaim_limiter: ReclaimRateLimiter::new(now),
            cooldown_ticks_remaining: 0,
            last_error: None,
        }));
        let notify = Arc::new(Notify::new());
        let task = tokio::spawn(run(
            sandbox_id,
            client,
            total_mib,
            config,
            mode,
            uffd_backed,
            Arc::clone(&state),
            Arc::clone(&notify),
        ));
        debug!(%sandbox_id, ?policy, ?mode, total_mib, "memory controller started");
        Self {
            state,
            notify,
            task,
        }
    }

    /// Operating mode this controller was started with.
    pub(crate) fn mode(&self) -> MemoryControllerMode {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).mode
    }

    /// Read handle for the metrics collector.
    pub(crate) fn guest_memory_source(&self) -> Arc<dyn GuestMemorySource> {
        Arc::new(BalloonStatsHandle {
            state: Arc::clone(&self.state),
        })
    }

    /// Update the policy and wake the controller so it reacts immediately.
    pub(crate) fn set_policy(&self, policy: SandboxMemoryPolicy) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).policy = policy;
        self.notify.notify_one();
    }

    pub(crate) fn status(
        &self,
        total_mib: u32,
        policy: SandboxMemoryPolicy,
        mode: MemoryControllerMode,
    ) -> SandboxMemoryStatus {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        status_from_state(&state, total_mib, policy, mode)
    }

    /// Cloneable status view of this controller, safe to read without the
    /// sandbox lock. The usage registry holds one so a batch usage read does
    /// not stall behind a sandbox that is pausing or snapshotting.
    pub(crate) fn status_handle(&self, total_mib: u32) -> MemoryStatusHandle {
        MemoryStatusHandle {
            state: Arc::clone(&self.state),
            total_mib,
        }
    }
}

/// Cloneable read-only view of a live controller's status.
#[derive(Clone)]
pub(crate) struct MemoryStatusHandle {
    state: Arc<Mutex<ControllerState>>,
    total_mib: u32,
}

impl MemoryStatusHandle {
    pub(crate) fn status(&self) -> SandboxMemoryStatus {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        status_from_state(&state, self.total_mib, state.policy, state.mode)
    }
}

fn status_from_state(
    state: &ControllerState,
    total_mib: u32,
    policy: SandboxMemoryPolicy,
    mode: MemoryControllerMode,
) -> SandboxMemoryStatus {
    let stats = state.stats.as_ref();
    let stats_age_ms = state
        .stats_received_at
        .map(|at| at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
    SandboxMemoryStatus {
        policy,
        mode,
        total_mib,
        target_balloon_mib: state.last_target_mib.unwrap_or(0),
        observed_target_mib: state.observed_target_mib,
        actual_balloon_mib: stats.map(|s| s.actual_mib.max(0) as u32),
        free_memory_bytes: stats.and_then(|s| s.free_memory).map(|v| v.max(0) as u64),
        available_memory_bytes: stats
            .and_then(|s| s.available_memory)
            .map(|v| v.max(0) as u64),
        stats_available: state.stats_supported && state.stats.is_some(),
        stats_age_ms,
        last_error: state.last_error.clone(),
    }
}

impl Drop for MemoryController {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Cloneable read handle on the controller's latest balloon statistics,
/// published to the metrics collector. Shares only the controller state mutex,
/// never the sandbox/backend lock.
pub(crate) struct BalloonStatsHandle {
    state: Arc<Mutex<ControllerState>>,
}

impl GuestMemorySource for BalloonStatsHandle {
    fn take_guest_memory_reading(&self) -> Option<GuestMemoryReading> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let received_at = state.stats_received_at?;
        // A sample older than two intervals is stale: report no guest memory
        // rather than a number the guest no longer stands behind.
        if stats_are_stale(received_at.elapsed(), state.stats_interval) {
            return None;
        }
        let (used_bytes, cache_bytes, oom_kills, alloc_stalls) = {
            let stats = state.stats.as_ref()?;
            (
                guest_used_bytes(stats)?,
                stats.disk_caches.unwrap_or(0).max(0) as u64,
                stats.oom_kill.unwrap_or(0).max(0) as u64,
                stats.alloc_stall.unwrap_or(0).max(0) as u64,
            )
        };
        let used_peak_bytes = std::mem::take(&mut state.used_peak_bytes).max(used_bytes);
        Some(GuestMemoryReading {
            used_bytes,
            used_peak_bytes,
            cache_bytes,
            oom_kills,
            alloc_stalls,
        })
    }
}

/// Guest used memory from balloon statistics: total minus available. `None`
/// when Firecracker did not report either side.
fn guest_used_bytes(stats: &BalloonStats) -> Option<u64> {
    let total = u64::try_from(stats.total_memory?).ok()?;
    let available = u64::try_from(stats.available_memory?).ok()?;
    Some(total.saturating_sub(available))
}

/// A statistics sample older than two polling intervals is stale: the guest
/// may have changed since, so metrics report no guest-memory fields rather
/// than a number the guest no longer stands behind.
fn stats_are_stale(age: Duration, interval: Duration) -> bool {
    age > interval * 2
}

/// Clamp a desired balloon size to the range the controller is allowed to
/// command. `min_usable_mib` is applied whenever `auto_like` is set — both
/// `Enforce` and `Observe` mode compute the SAME floor for `Auto` policy, so
/// `Observe` mode's `observedTargetMib` is never misleading about what
/// `Enforce` would actually do. A manual policy is an explicit operator
/// request and is honored verbatim within `[0, total]`.
fn clamp_target(desired_mib: i64, total_mib: u32, min_usable_mib: u32, auto_like: bool) -> u32 {
    let ceiling = if auto_like {
        total_mib.saturating_sub(min_usable_mib)
    } else {
        total_mib
    };
    desired_mib.clamp(0, i64::from(ceiling)) as u32
}

/// Applies `target` through the stateful PATCH-suppression / mode-gating
/// rules. `force_reassert` bypasses the "already sent" short-circuit (used
/// after a pressure or staleness deflate, where re-asserting the request
/// matters even if the number happens to match the last one sent).
async fn apply_target(
    client: &UnixSocketClient,
    state: &Arc<Mutex<ControllerState>>,
    sandbox_id: SandboxId,
    target: u32,
    mode: MemoryControllerMode,
    force_reassert: bool,
) {
    if mode == MemoryControllerMode::Observe {
        // Shadow mode: NEVER PATCH. The caller has already recorded
        // observed_target_mib before calling this function.
        return;
    }

    let (already_sent, actual_diverged) = {
        let s = state.lock().unwrap_or_else(|e| e.into_inner());
        let already = s.last_target_mib == Some(target);
        let diverged = match (&s.stats, s.last_target_mib) {
            (Some(stats), Some(last)) => {
                stats.actual_mib.saturating_sub(last as i32).unsigned_abs()
                    > ACTUAL_DIVERGENCE_REASSERT_THRESHOLD_MIB
            }
            _ => false,
        };
        (already, diverged)
    };
    if already_sent && !force_reassert && !actual_diverged {
        return;
    }

    match client
        .request_no_content(
            Method::PATCH,
            "/balloon",
            Some(&BalloonUpdate::new(target as i32)),
        )
        .await
    {
        Ok(()) => {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.last_target_mib = Some(target);
            s.last_error = None;
            debug!(%sandbox_id, target_mib = target, "balloon target updated");
        }
        Err(err) => {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.last_error = Some(err.to_string());
            debug!(%sandbox_id, error = %err, "balloon update failed; will retry");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    sandbox_id: SandboxId,
    client: UnixSocketClient,
    total_mib: u32,
    config: MemoryAutoscalingConfig,
    mode: MemoryControllerMode,
    uffd_backed: bool,
    state: Arc<Mutex<ControllerState>>,
    notify: Arc<Notify>,
) {
    let interval = Duration::from_secs(config.stats_interval_s.max(1));
    let mut ticker = time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    // `stats_interval_s` is applied by `set_balloon` at boot REGARDLESS of
    // whether autoscaling is enabled (see instance.rs), so this PATCH is
    // normally a no-op confirming the queue that already exists. VMs
    // restored from snapshots taken before stats were enabled have no
    // queue; Firecracker rejects enabling it post-boot. Probe once so we
    // degrade to inert instead of logging an error every tick.
    if config.stats_interval_s > 0 {
        if let Err(err) = client
            .request_no_content(
                Method::PATCH,
                "/balloon/statistics",
                Some(&BalloonStatsUpdate::new(
                    config.stats_interval_s.max(1) as i32
                )),
            )
            .await
        {
            warn!(
                %sandbox_id,
                error = %err,
                "balloon statistics unavailable (legacy snapshot without a stats queue); \
                 autoscaling degraded to inert for this VM"
            );
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stats_supported = false;
        }
    } else {
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats_supported = false;
    }

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = notify.notified() => {}
        }

        let (policy, stats_supported) = {
            let s = state.lock().unwrap_or_else(|e| e.into_inner());
            (s.policy, s.stats_supported)
        };

        if stats_supported {
            match client
                .request::<(), BalloonStats>(Method::GET, "/balloon/statistics", None)
                .await
            {
                Ok(stats) => {
                    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(used) = guest_used_bytes(&stats) {
                        s.used_peak_bytes = s.used_peak_bytes.max(used);
                    }
                    s.stats = Some(stats);
                    s.stats_received_at = Some(Instant::now());
                }
                Err(err) => {
                    // Transient (VM paused mid-tick, socket hiccup): hold
                    // position and retry next tick. Holding is the safe
                    // direction — deflating on missing data could OOM the
                    // guest, inflating on missing data could starve it.
                    debug!(%sandbox_id, error = %err, "balloon stats poll failed; holding");
                    state.lock().unwrap_or_else(|e| e.into_inner()).last_error =
                        Some(err.to_string());
                }
            }
        }

        // Manual policy is ADVISORY: PATCH verbatim within [0, total].
        // `deflate_on_oom` stays armed in the guest's balloon device
        // regardless of policy — this does not override that relief valve.
        if let SandboxMemoryPolicy::Manual { usable_mib } = policy {
            let target = clamp_target(
                i64::from(total_mib) - i64::from(usable_mib),
                total_mib,
                0,
                false,
            );
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observed_target_mib = target;
            apply_target(&client, &state, sandbox_id, target, mode, false).await;
            continue;
        }

        // Auto policy requires live stats to compute anything.
        if !stats_supported {
            continue;
        }
        let (stats, received_at) = {
            let s = state.lock().unwrap_or_else(|e| e.into_inner());
            match (s.stats.clone(), s.stats_received_at) {
                (Some(stats), Some(at)) => (stats, at),
                _ => continue,
            }
        };

        let age = received_at.elapsed();
        if age > interval * 4 {
            // Stale beyond 4x interval: give memory back. Never inflate on
            // stale data.
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observed_target_mib = 0;
            apply_target(&client, &state, sandbox_id, 0, mode, true).await;
            continue;
        }
        if age > interval * 2 {
            // Stale beyond 2x interval: hold, do not act on it.
            continue;
        }

        let pressure_triggered = {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.pressure.observe_and_check_growth(&stats)
        };
        let available_mib = stats.available_memory.unwrap_or(0).max(0) / (1024 * 1024);
        let actual_mib = i64::from(stats.actual_mib.max(0));
        let low = i64::from(config.low_watermark_mib);
        let high = i64::from(config.high_watermark_mib);

        if pressure_triggered || available_mib < low {
            // Immediate full deflate of the deficit, plus a cooldown before
            // inflation may resume.
            let deficit = (low - available_mib).max(0);
            let desired = actual_mib - deficit;
            let target = clamp_target(desired, total_mib, config.min_usable_mib, true);
            {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.observed_target_mib = target;
                s.cooldown_ticks_remaining = config.pressure_cooldown_ticks;
            }
            apply_target(&client, &state, sandbox_id, target, mode, true).await;
            continue;
        }

        let cooldown_active = {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cooldown_ticks_remaining > 0 {
                s.cooldown_ticks_remaining -= 1;
                true
            } else {
                false
            }
        };

        let desired = if available_mib > high && !cooldown_active && !uffd_backed {
            let excess = (available_mib - high).max(0);
            let desired_step = excess.min(i64::from(config.inflate_step_mib)).max(0) as u32;
            let capped_step = {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.reclaim_limiter.cap_step(
                    desired_step,
                    config.max_reclaim_mib_per_minute,
                    Instant::now(),
                )
            };
            actual_mib + i64::from(capped_step)
        } else {
            // Inside the band, in cooldown, or UFFD-backed (never inflate):
            // hold the current inflation.
            actual_mib
        };

        let target = clamp_target(desired, total_mib, config.min_usable_mib, true);
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observed_target_mib = target;
        apply_target(&client, &state, sandbox_id, target, mode, false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_target_enforces_floor_only_for_auto_like() {
        assert_eq!(clamp_target(10_000, 8192, 256, true), 8192 - 256);
        assert_eq!(clamp_target(10_000, 8192, 256, false), 8192);
        assert_eq!(clamp_target(-5, 8192, 256, true), 0);
    }

    #[test]
    fn reclaim_rate_limiter_caps_within_window() {
        let t0 = Instant::now();
        let mut limiter = ReclaimRateLimiter::new(t0);
        assert_eq!(limiter.cap_step(600, 1000, t0), 600);
        assert_eq!(
            limiter.cap_step(600, 1000, t0 + Duration::from_secs(1)),
            400
        );
        // New window: resets.
        assert_eq!(
            limiter.cap_step(600, 1000, t0 + Duration::from_secs(61)),
            600
        );
    }

    #[test]
    fn reclaim_rate_limiter_zero_cap_disables_limiting() {
        let t0 = Instant::now();
        let mut limiter = ReclaimRateLimiter::new(t0);
        assert_eq!(limiter.cap_step(10_000, 0, t0), 10_000);
    }

    #[test]
    fn pressure_tracker_only_fires_on_growth_not_first_observation() {
        let mut tracker = PressureTracker::default();
        let stats = BalloonStats {
            oom_kill: Some(5),
            alloc_stall: Some(2),
            ..Default::default()
        };
        // First observation establishes the baseline; a pre-existing
        // nonzero counter must not immediately fire (it may be historical).
        assert!(!tracker.observe_and_check_growth(&stats));
        let grown = BalloonStats {
            oom_kill: Some(6),
            alloc_stall: Some(2),
            ..Default::default()
        };
        assert!(tracker.observe_and_check_growth(&grown));
    }

    #[test]
    fn guest_used_bytes_is_total_minus_available() {
        let stats = BalloonStats {
            total_memory: Some(2 * 1024 * 1024 * 1024),
            available_memory: Some(1024 * 1024 * 1024),
            ..Default::default()
        };
        assert_eq!(guest_used_bytes(&stats), Some(1024 * 1024 * 1024));
        let missing = BalloonStats::default();
        assert_eq!(guest_used_bytes(&missing), None);
    }

    #[test]
    fn stats_are_stale_beyond_two_intervals() {
        let interval = Duration::from_secs(5);
        assert!(!stats_are_stale(Duration::from_secs(10), interval));
        assert!(stats_are_stale(Duration::from_secs(11), interval));
    }

    fn controller_state(
        stats: Option<BalloonStats>,
        received_at: Option<Instant>,
        interval: Duration,
        used_peak_bytes: u64,
    ) -> Arc<Mutex<ControllerState>> {
        Arc::new(Mutex::new(ControllerState {
            policy: SandboxMemoryPolicy::Manual { usable_mib: 2048 },
            mode: MemoryControllerMode::Observe,
            last_target_mib: None,
            observed_target_mib: 0,
            stats,
            used_peak_bytes,
            stats_received_at: received_at,
            stats_interval: interval,
            stats_supported: true,
            pressure: PressureTracker::default(),
            reclaim_limiter: ReclaimRateLimiter::new(Instant::now()),
            cooldown_ticks_remaining: 0,
            last_error: None,
        }))
    }

    #[test]
    fn guest_memory_reading_drains_peak_and_copies_counters() {
        let state = controller_state(
            Some(BalloonStats {
                total_memory: Some(2 * 1024 * 1024 * 1024),
                available_memory: Some(1024 * 1024 * 1024),
                disk_caches: Some(256 * 1024 * 1024),
                oom_kill: Some(2),
                alloc_stall: Some(1),
                ..Default::default()
            }),
            Some(Instant::now()),
            Duration::from_secs(5),
            1_500_000_000,
        );
        let handle = BalloonStatsHandle { state };
        let reading = handle
            .take_guest_memory_reading()
            .expect("fresh statistics");
        assert_eq!(reading.used_bytes, 1024 * 1024 * 1024);
        assert_eq!(reading.used_peak_bytes, 1_500_000_000);
        assert_eq!(reading.cache_bytes, 256 * 1024 * 1024);
        assert_eq!(reading.oom_kills, 2);
        assert_eq!(reading.alloc_stalls, 1);

        let drained = handle
            .take_guest_memory_reading()
            .expect("still fresh statistics");
        assert_eq!(
            drained.used_peak_bytes,
            1024 * 1024 * 1024,
            "the peak never reads below the current gauge"
        );
    }

    #[test]
    fn guest_memory_reading_is_absent_without_statistics() {
        let handle = BalloonStatsHandle {
            state: controller_state(None, None, Duration::from_secs(5), 0),
        };
        assert!(handle.take_guest_memory_reading().is_none());
    }

    /// With autoscaling disabled the controller is spawned in `observe`
    /// semantics: it must poll statistics for `memoryStatus`/metrics but never
    /// `PATCH /balloon`.
    #[tokio::test]
    async fn disabled_autoscaling_polls_stats_without_patching_the_balloon() {
        use std::convert::Infallible;

        use http_body_util::Full;
        use hyper::body::{Bytes, Incoming};
        use hyper::server::conn::http1;
        use hyper::service::service_fn;
        use hyper::{Method, Request, Response, StatusCode};
        use hyper_util::rt::TokioIo;
        use tempfile::tempdir;
        use tokio::net::UnixListener;

        let temp = tempdir().expect("tempdir");
        let socket_path = temp.path().join("firecracker.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind unix socket");
        let requests: Arc<Mutex<Vec<(Method, String)>>> = Arc::default();
        let stats_seen = Arc::new(Notify::new());

        let server = tokio::spawn({
            let requests = Arc::clone(&requests);
            let stats_seen = Arc::clone(&stats_seen);
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let requests = Arc::clone(&requests);
                    let stats_seen = Arc::clone(&stats_seen);
                    tokio::spawn(async move {
                        let _ = http1::Builder::new()
                            .keep_alive(false)
                            .serve_connection(
                                TokioIo::new(stream),
                                service_fn(move |req: Request<Incoming>| {
                                    let requests = Arc::clone(&requests);
                                    let stats_seen = Arc::clone(&stats_seen);
                                    async move {
                                        requests
                                            .lock()
                                            .unwrap()
                                            .push((req.method().clone(), req.uri().path().to_string()));
                                        let body = if req.method() == Method::GET {
                                            stats_seen.notify_one();
                                            Bytes::from_static(
                                                br#"{"target_pages":0,"actual_pages":0,"target_mib":0,"actual_mib":0,"total_memory":2147483648,"available_memory":1073741824,"disk_caches":268435456,"oom_kill":3,"alloc_stall":1}"#,
                                            )
                                        } else {
                                            Bytes::new()
                                        };
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(
                                                    hyper::header::CONTENT_TYPE,
                                                    "application/json",
                                                )
                                                .body(Full::new(body))
                                                .expect("build response"),
                                        )
                                    }
                                }),
                            )
                            .await;
                    });
                }
            }
        });

        let config = MemoryAutoscalingConfig {
            enabled: false,
            stats_interval_s: 1,
            ..Default::default()
        };
        let controller = MemoryController::spawn(
            SandboxId::new(),
            UnixSocketClient::new(socket_path),
            2048,
            SandboxMemoryPolicy::Manual { usable_mib: 2048 },
            config,
            MemoryControllerMode::Observe,
            false,
        );
        tokio::time::timeout(Duration::from_secs(2), stats_seen.notified())
            .await
            .expect("controller polls balloon statistics");

        let reading = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(reading) = controller.guest_memory_source().take_guest_memory_reading()
                {
                    return reading;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("statistics became readable");
        assert_eq!(reading.used_bytes, 1024 * 1024 * 1024);
        assert_eq!(reading.oom_kills, 3);
        assert_eq!(reading.alloc_stalls, 1);

        tokio::time::sleep(Duration::from_millis(100)).await;
        let requests = requests.lock().unwrap().clone();
        assert!(
            requests
                .iter()
                .any(|(method, path)| *method == Method::PATCH && path == "/balloon/statistics"),
            "the statistics queue is enabled for metrics: {requests:?}"
        );
        assert!(
            !requests
                .iter()
                .any(|(method, path)| *method == Method::PATCH && path == "/balloon"),
            "disabled autoscaling must never move the balloon: {requests:?}"
        );

        drop(controller);
        server.abort();
    }
}
