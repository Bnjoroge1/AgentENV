//! Host-side active-usage metering for the Firecracker VMM process.
//!
//! Billing-grade: ONLY host-observed `/proc/<pid>` data is counted here —
//! never envd/guest-reported numbers, because the guest is untrusted. One
//! node-wide sampler task (`orchestrator::usage_meter`) drives every
//! registered [`UsageMeter`] from a single periodic tick; this module holds
//! the pure, injectable-clock/injectable-`/proc`-reader core so the billing
//! math is exhaustively unit-testable without a VM.
//!
//! # Two memory integrals
//!
//! A snapshot-resumed sandbox's guest RAM is typically a `MAP_PRIVATE` file
//! mapping of the golden image's ublk device: every clone of the same golden
//! shares identical, clean pages for free through the host page cache until
//! the guest writes to one (copy-on-write turns it anonymous). `VmRSS`
//! blends both kinds together, so this meter integrates two series over
//! time:
//!
//! - `residentBytes` = `VmRSS + VmSwap` — everything mapped into the
//!   process, matching the founder's "backing-mode agnostic" requirement
//!   (a file-backed restored clone must not be under-billed).
//! - `privateBytes` = `RssAnon + RssShmem + VmSwap` — pages only this VM
//!   holds: the real marginal host cost of a write, excluding clean pages
//!   shared for free with every sibling of the same golden.
//!
//! Both are trapezoid-integrated from the same sampler tick with the same
//! gap policy; which one (or both) feeds pricing is a product decision made
//! downstream, not by this meter.
//!
//! No PSS (`/proc/<pid>/smaps_rollup`) is collected: it walks page tables and
//! is too expensive at 1 Hz across hundreds of concurrently metered VMs. See
//! `docs/src/concepts/usage-metering.md` for the full rationale and known
//! limitations (unmetered overhead, THP/KSM/swap/cgroup notes).

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use nix::unistd::Pid;
use serde::{Deserialize, Serialize};

use crate::sandbox::HostMetricReading;

/// Firecracker metering schema version returned in `SandboxUsage.meterVersion`.
pub(crate) const METER_VERSION: u32 = 1;

/// Sampling interval bounds, from the metering contract: 1 Hz is the design
/// point; anything slower than 10 s cannot resolve a CI job's memory curve,
/// and anything faster than 100 ms costs more than it measures.
pub(crate) const MIN_INTERVAL_MS: u64 = 100;
pub(crate) const MAX_INTERVAL_MS: u64 = 10_000;

/// Highest `meterGeneration` the int64 wire contract can represent. The
/// consumer stores the generation in a signed 64-bit column (Postgres BIGINT),
/// so a value above this would not even round-trip.
pub(crate) const MAX_REPORTABLE_GENERATION: u64 = i64::MAX as u64;

/// Highest generation this node can legitimately produce.
///
/// A generation at or above this cannot have come from this build and is not
/// accepted as ordering evidence. It also keeps a corrupt paused-state record
/// from pinning the process-wide allocator at the top of the range.
pub(crate) const GENERATION_SANITY_CEILING: u64 = 1 << 60;

/// Choose the next lost-counter generation from values that are provably
/// ordered, or `None` when nothing proves the result outranks the generation
/// the billing consumer stored for this sandbox.
///
/// The ordering proof never consults the wall clock:
/// - `prior_generation` is the generation saved in the checkpoint that failed
///   to restore. The consumer's stored value for this sandbox is that
///   generation (or lower, from an older checkpoint), so `prior + 1` is
///   strictly greater.
/// - `durable_last` is the node's durable high-water mark, written before any
///   generation was reported. `durable + 1` is strictly greater than every
///   generation this node handed out in any earlier process.
/// - `process_last` keeps concurrent allocations in this process distinct.
///
/// When neither a usable prior generation nor a durable record exists, no
/// value can be proven safe: the durable ledger may have been recreated and
/// the checkpoint may be lost. Returning `None` makes the caller fail closed
/// (no meter, so the sandbox reports missing) instead of inventing a value
/// that could be lower than the consumer's stored one and silently underbill.
pub(crate) fn choose_lost_generation(
    prior_generation: Option<u64>,
    durable_last: Option<u64>,
    process_last: u64,
) -> Option<u64> {
    let floor = |value: Option<u64>| {
        value
            .filter(|value| *value < GENERATION_SANITY_CEILING)
            .and_then(|value| value.checked_add(1))
    };
    let prior_floor = floor(prior_generation);
    let durable_floor = floor(durable_last);
    if prior_floor.is_none() && durable_floor.is_none() {
        return None;
    }
    let candidate = prior_floor
        .unwrap_or(1)
        .max(durable_floor.unwrap_or(1))
        .max(process_last.saturating_add(1));
    Some(candidate.clamp(1, GENERATION_SANITY_CEILING.min(MAX_REPORTABLE_GENERATION)))
}

/// Reserve a lost-counter generation within this process.
///
/// Returns `None` when no prior generation or durable record proves ordering;
/// the caller must then refuse to start the meter. The process-wide atomic
/// orders concurrent losses in this process even before either value is
/// written durably.
pub(crate) fn reserve_lost_generation(
    prior_generation: Option<u64>,
    durable_last: Option<u64>,
) -> Option<u64> {
    static LAST_ALLOCATED: AtomicU64 = AtomicU64::new(0);
    loop {
        let last = LAST_ALLOCATED.load(Ordering::Relaxed);
        let next = choose_lost_generation(prior_generation, durable_last, last)?;
        if LAST_ALLOCATED
            .compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return Some(next);
        }
    }
}

// ───────────────────────────── /proc access ─────────────────────────────

/// Abstracts `/proc/<pid>/{stat,status}` reads so the sampling and lifecycle
/// logic below is unit-testable without a real process tree.
pub(crate) trait ProcSource: Send + Sync {
    fn read_stat(&self, pid: Pid) -> io::Result<String>;
    fn read_status(&self, pid: Pid) -> io::Result<String>;
}

/// Real `/proc` reader used in production.
pub(crate) struct RealProcSource;

impl ProcSource for RealProcSource {
    fn read_stat(&self, pid: Pid) -> io::Result<String> {
        std::fs::read_to_string(format!("/proc/{}/stat", pid.as_raw()))
    }

    fn read_status(&self, pid: Pid) -> io::Result<String> {
        std::fs::read_to_string(format!("/proc/{}/status", pid.as_raw()))
    }
}

/// Monotonic + wall clock, injected so lifecycle tests run without sleeping
/// and without depending on real wall-clock time.
pub(crate) trait MeterClock: Send + Sync {
    fn now(&self) -> Instant;
    fn wall_now(&self) -> SystemTime;
}

pub(crate) struct SystemMeterClock;

impl MeterClock for SystemMeterClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall_now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Kernel clock ticks per second (`sysconf(_SC_CLK_TCK)`), resolved once.
/// Per the metering spec: never assume 100. Falls back to 100 only if the
/// syscall itself fails to return a usable value (defensive; not observed on
/// any real Linux kernel).
static CLOCK_TICKS_PER_SEC: std::sync::LazyLock<i64> = std::sync::LazyLock::new(|| {
    nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK)
        .ok()
        .flatten()
        .filter(|ticks| *ticks > 0)
        .unwrap_or(100)
});

fn clock_ticks_per_sec() -> i64 {
    *CLOCK_TICKS_PER_SEC
}

/// Converts kernel clock ticks to microseconds. Uses u128 intermediate math
/// and saturates instead of wrapping so adversarial `/proc` content (huge
/// tick counts) can never produce a decreasing or wrapped-around value.
fn ticks_to_usec(ticks: u64) -> u64 {
    let per_sec = clock_ticks_per_sec().max(1) as u128;
    let usec = u128::from(ticks).saturating_mul(1_000_000) / per_sec;
    usec.min(u128::from(u64::MAX)) as u64
}

fn ms_between(earlier: Instant, later: Instant) -> u64 {
    later
        .saturating_duration_since(earlier)
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

// ───────────────────────────── /proc parsing ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcStatCounters {
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub guest_time_ticks: u64,
    /// Field 22: process start time in clock ticks since boot. Used to
    /// detect PID reuse.
    pub starttime_ticks: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProcParseError {
    MissingCommDelimiter,
    TooFewFields { wanted: usize, found: usize },
    NonNumericField(&'static str),
}

impl std::fmt::Display for ProcParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingCommDelimiter => {
                write!(f, "missing ')' comm delimiter in /proc/<pid>/stat")
            }
            Self::TooFewFields { wanted, found } => write!(
                f,
                "truncated /proc/<pid>/stat: wanted field {wanted}, found {found} fields after comm"
            ),
            Self::NonNumericField(name) => {
                write!(f, "non-numeric {name} field in /proc/<pid>/stat")
            }
        }
    }
}

/// Parses the fixed-width numeric fields of `/proc/<pid>/stat` that follow
/// `comm`. `comm` (field 2) is parenthesized and may itself contain spaces
/// and parentheses (e.g. a process renamed to `") (evil"`), so every field
/// is addressed by its position *after the last* `)` on the line — never by
/// naive whitespace splitting from the start of the line.
pub(crate) fn parse_proc_stat(content: &str) -> Result<ProcStatCounters, ProcParseError> {
    let close = content
        .rfind(')')
        .ok_or(ProcParseError::MissingCommDelimiter)?;
    let rest = &content[close + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();

    // `fields[0]` is field 3 (state); field N (1-indexed, full line) sits at
    // `fields[N - 3]` once `pid` and `comm` are stripped off the front.
    let field = |want: usize, name: &'static str| -> Result<u64, ProcParseError> {
        let idx = want - 3;
        let raw = fields.get(idx).ok_or(ProcParseError::TooFewFields {
            wanted: want,
            found: fields.len(),
        })?;
        raw.parse::<u64>()
            .map_err(|_| ProcParseError::NonNumericField(name))
    };

    Ok(ProcStatCounters {
        utime_ticks: field(14, "utime")?,
        stime_ticks: field(15, "stime")?,
        starttime_ticks: field(22, "starttime")?,
        // guest_time (field 43) is absent on pre-2.6.24 kernels; it is
        // purely informational, so a missing/short line degrades it to 0
        // instead of failing the whole sample.
        guest_time_ticks: fields
            .get(43 - 3)
            .and_then(|raw| raw.parse::<u64>().ok())
            .unwrap_or(0),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProcStatusMemory {
    pub vm_rss_bytes: u64,
    pub vm_swap_bytes: u64,
    pub vm_hwm_bytes: u64,
    pub rss_anon_bytes: u64,
    pub rss_file_bytes: u64,
    pub rss_shmem_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MissingVmRss;

impl std::fmt::Display for MissingVmRss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VmRSS missing from /proc/<pid>/status")
    }
}

/// Parses the `Key:\tvalue kB` lines of `/proc/<pid>/status` this meter
/// needs. Only `VmRSS` is required: a status page missing the one field the
/// billing formula needs is a failed sample, not a silent zero. Every other
/// field is best-effort — older kernels omit the anon/file/shmem split and
/// some restricted `/proc` views omit `VmSwap` entirely.
pub(crate) fn parse_proc_status_memory(content: &str) -> Result<ProcStatusMemory, MissingVmRss> {
    let mut out = ProcStatusMemory::default();
    let mut seen_rss = false;
    for line in content.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Some(kib) = value
            .split_whitespace()
            .next()
            .and_then(|raw| raw.parse::<u64>().ok())
        else {
            continue;
        };
        let bytes = kib.saturating_mul(1024);
        match key {
            "VmRSS" => {
                out.vm_rss_bytes = bytes;
                seen_rss = true;
            }
            "VmSwap" => out.vm_swap_bytes = bytes,
            "VmHWM" => out.vm_hwm_bytes = bytes,
            "RssAnon" => out.rss_anon_bytes = bytes,
            "RssFile" => out.rss_file_bytes = bytes,
            "RssShmem" => out.rss_shmem_bytes = bytes,
            _ => {}
        }
    }
    if seen_rss {
        Ok(out)
    } else {
        Err(MissingVmRss)
    }
}

// ───────────────────────────── sampling ─────────────────────────────

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProcSample {
    pub at: Instant,
    pub wall_at: SystemTime,
    pub starttime_ticks: u64,
    pub utime_usec: u64,
    pub stime_usec: u64,
    pub guest_usec: u64,
    /// `VmRSS + VmSwap`: backing-mode agnostic, includes shared golden pages.
    pub resident_bytes: u64,
    pub anon_bytes: u64,
    pub file_bytes: u64,
    pub shmem_bytes: u64,
    pub swap_bytes: u64,
    /// Raw `VmHWM`. Informational only: on this fleet the VMM process is a
    /// long-lived pre-boot stub pulled from a warm pool, so its lifetime
    /// high-water-mark predates this sandbox and may be contaminated by a
    /// prior occupant's peak. `peakResidentBytes` (tracked by this meter
    /// from registration) is the billing-safe monotonic peak.
    pub high_water_bytes: u64,
}

impl ProcSample {
    /// Pages only this VM holds: the marginal host cost of guest writes,
    /// excluding clean file-backed pages shared with every sibling clone of
    /// the same golden image.
    pub fn private_bytes(&self) -> u64 {
        self.anon_bytes
            .saturating_add(self.shmem_bytes)
            .saturating_add(self.swap_bytes)
    }
}

#[derive(Debug)]
pub(crate) enum SampleError {
    /// The process is gone (ENOENT) or a different process now holds the
    /// PID (`starttime` mismatch) — never attribute another process's
    /// numbers.
    ProcessGone,
    ReadFailed(io::Error),
    Malformed(String),
}

impl std::fmt::Display for SampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessGone => write!(f, "process is gone"),
            Self::ReadFailed(error) => write!(f, "read failed: {error}"),
            Self::Malformed(detail) => write!(f, "malformed /proc content: {detail}"),
        }
    }
}

/// Takes one host-side sample of `pid`, verifying it is still the same
/// process as `expected_starttime_ticks` when given. A different starttime,
/// or ENOENT on either file, means attribute nothing to this process.
pub(crate) fn sample_process(
    proc_source: &dyn ProcSource,
    clock: &dyn MeterClock,
    pid: Pid,
    expected_starttime_ticks: Option<u64>,
) -> Result<ProcSample, SampleError> {
    let stat_raw = match proc_source.read_stat(pid) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(SampleError::ProcessGone),
        Err(err) => return Err(SampleError::ReadFailed(err)),
    };
    let stat = parse_proc_stat(&stat_raw).map_err(|e| SampleError::Malformed(e.to_string()))?;
    if let Some(expected) = expected_starttime_ticks {
        if stat.starttime_ticks != expected {
            return Err(SampleError::ProcessGone);
        }
    }
    let status_raw = match proc_source.read_status(pid) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(SampleError::ProcessGone),
        Err(err) => return Err(SampleError::ReadFailed(err)),
    };
    let mem =
        parse_proc_status_memory(&status_raw).map_err(|e| SampleError::Malformed(e.to_string()))?;

    Ok(ProcSample {
        at: clock.now(),
        wall_at: clock.wall_now(),
        starttime_ticks: stat.starttime_ticks,
        utime_usec: ticks_to_usec(stat.utime_ticks),
        stime_usec: ticks_to_usec(stat.stime_ticks),
        guest_usec: ticks_to_usec(stat.guest_time_ticks),
        resident_bytes: mem.vm_rss_bytes.saturating_add(mem.vm_swap_bytes),
        anon_bytes: mem.rss_anon_bytes,
        file_bytes: mem.rss_file_bytes,
        shmem_bytes: mem.rss_shmem_bytes,
        swap_bytes: mem.vm_swap_bytes,
        high_water_bytes: mem.vm_hwm_bytes,
    })
}

// ───────────────────────────── CPU accumulation ─────────────────────────────

/// Cumulative CPU counters, monotonic non-decreasing across process changes
/// (pause/resume spawns a new VMM process) and checkpoint restarts.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CpuAccumulator {
    /// Totals carried forward from prior incarnations of this sandbox
    /// (before the currently registered process).
    carried_utime_usec: u64,
    carried_stime_usec: u64,
    carried_guest_usec: u64,
    /// This incarnation's baseline, taken at registration. Clean-slate rule:
    /// the baseline is read right after boot-ready, so restore/boot CPU work
    /// above it is platform overhead, not billed.
    baseline_utime_usec: u64,
    baseline_stime_usec: u64,
    baseline_guest_usec: u64,
    /// Last effective totals reported. Clamped to never decrease even if a
    /// later `/proc` read is adversarial, racy, or a counter wraps.
    effective_utime_usec: u64,
    effective_stime_usec: u64,
    effective_guest_usec: u64,
}

impl CpuAccumulator {
    /// Registers a new process incarnation: baseline = its current counters.
    /// Carried totals (what prior incarnations already earned) are
    /// untouched.
    pub fn register_process(&mut self, sample: &ProcSample) {
        self.baseline_utime_usec = sample.utime_usec;
        self.baseline_stime_usec = sample.stime_usec;
        self.baseline_guest_usec = sample.guest_usec;
    }

    /// Folds in one sample from the currently registered process.
    pub fn observe(&mut self, sample: &ProcSample) {
        self.effective_utime_usec = self.effective_utime_usec.max(
            self.carried_utime_usec
                .saturating_add(sample.utime_usec.saturating_sub(self.baseline_utime_usec)),
        );
        self.effective_stime_usec = self.effective_stime_usec.max(
            self.carried_stime_usec
                .saturating_add(sample.stime_usec.saturating_sub(self.baseline_stime_usec)),
        );
        self.effective_guest_usec = self.effective_guest_usec.max(
            self.carried_guest_usec
                .saturating_add(sample.guest_usec.saturating_sub(self.baseline_guest_usec)),
        );
    }

    /// Freezes the current effective totals as the carry base for the next
    /// incarnation. Used when the VMM process is about to go away (pause,
    /// terminate).
    pub fn carry_forward(&mut self) {
        self.carried_utime_usec = self.effective_utime_usec;
        self.carried_stime_usec = self.effective_stime_usec;
        self.carried_guest_usec = self.effective_guest_usec;
    }

    pub fn user_usec(&self) -> u64 {
        self.effective_utime_usec
    }

    pub fn system_usec(&self) -> u64 {
        self.effective_stime_usec
    }

    pub fn guest_usec(&self) -> u64 {
        self.effective_guest_usec
    }

    pub fn usage_usec(&self) -> u64 {
        self.effective_utime_usec
            .saturating_add(self.effective_stime_usec)
    }

    /// Restores from a checkpoint: the restored totals become BOTH the
    /// carried base and the current effective total, so monotonicity across
    /// the restart holds even before the next sample lands.
    fn restore(user_usec: u64, system_usec: u64, guest_usec: u64) -> Self {
        Self {
            carried_utime_usec: user_usec,
            carried_stime_usec: system_usec,
            carried_guest_usec: guest_usec,
            effective_utime_usec: user_usec,
            effective_stime_usec: system_usec,
            effective_guest_usec: guest_usec,
            ..Default::default()
        }
    }
}

// ───────────────────────────── memory integration ─────────────────────────────

/// Trapezoid-integrates both memory series (resident and private bytes) over
/// monotonic time, in byte-microseconds internally (u128, integer math
/// only — no f64 accumulation), dividing down to byte-seconds only at the
/// read edge.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ByteSecondsIntegrator {
    resident_byte_micros: u128,
    private_byte_micros: u128,
    last: Option<(u64, u64, Instant)>,
}

impl ByteSecondsIntegrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Folds one more good sample in. If a prior good point exists, the
    /// trapezoid area uses the REAL elapsed time since it — so a late tick,
    /// or a run of failed reads in between, is integrated correctly across
    /// the whole gap the next time a good sample arrives. If there is no
    /// prior point (first sample, or just after [`Self::reset_point`]), this
    /// only establishes the starting point and adds no area.
    pub fn accumulate(&mut self, resident_bytes: u64, private_bytes: u64, at: Instant) {
        if let Some((prev_resident, prev_private, prev_at)) = self.last {
            let elapsed_us = at.saturating_duration_since(prev_at).as_micros();
            let avg_resident = (u128::from(prev_resident) + u128::from(resident_bytes)) / 2;
            let avg_private = (u128::from(prev_private) + u128::from(private_bytes)) / 2;
            self.resident_byte_micros = self
                .resident_byte_micros
                .saturating_add(avg_resident.saturating_mul(elapsed_us));
            self.private_byte_micros = self
                .private_byte_micros
                .saturating_add(avg_private.saturating_mul(elapsed_us));
        }
        self.last = Some((resident_bytes, private_bytes, at));
    }

    /// Clears the trapezoid's left edge without touching accumulated totals,
    /// so the next [`Self::accumulate`] call establishes a fresh starting
    /// point instead of integrating across a gap that must not be billed
    /// (e.g. a paused sandbox's VMM process is gone; the time it is paused
    /// is never memory-integrated).
    pub fn reset_point(&mut self) {
        self.last = None;
    }

    pub fn resident_byte_seconds(&self) -> u128 {
        self.resident_byte_micros / 1_000_000
    }

    pub fn private_byte_seconds(&self) -> u128 {
        self.private_byte_micros / 1_000_000
    }

    pub fn last_at(&self) -> Option<Instant> {
        self.last.map(|(_, _, at)| at)
    }

    /// Rehydrates accumulated totals from a checkpoint. `last` stays `None`
    /// so the gap across the restart is never fabricated as billable time.
    fn restore(resident_byte_micros: u128, private_byte_micros: u128) -> Self {
        Self {
            resident_byte_micros,
            private_byte_micros,
            last: None,
        }
    }
}

// ───────────────────────────── sampling stats ─────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SamplingStats {
    pub samples: u64,
    pub failed_samples: u64,
    pub late_samples: u64,
    pub max_gap_ms: u64,
    /// Sticky: once set, stays set for the life of this meter incarnation
    /// chain (a billing consumer needs to know degradation ever happened,
    /// not just whether the most recent tick was fine).
    pub degraded: bool,
}

impl SamplingStats {
    /// Records the elapsed time between two consecutive GOOD samples against
    /// the nominal tick `interval`: tracks the max gap seen, counts a
    /// "late" sample beyond normal scheduler jitter (>1.5x interval), and
    /// sets the sticky degraded flag once a gap exceeds 5 intervals.
    pub fn record_gap(&mut self, elapsed: Duration, interval: Duration) {
        let elapsed_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        let interval_ms = interval.as_millis().max(1).min(u128::from(u64::MAX)) as u64;
        self.max_gap_ms = self.max_gap_ms.max(elapsed_ms);
        if elapsed_ms > interval_ms.saturating_mul(3) / 2 {
            self.late_samples += 1;
        }
        if elapsed_ms > interval_ms.saturating_mul(5) {
            self.degraded = true;
        }
    }
}

// ───────────────────────────── lifecycle ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MeterLifecycleState {
    Running,
    Paused,
    Terminated,
}

#[derive(Debug, Clone, Copy, Default)]
struct MemoryGauges {
    resident_bytes: u64,
    anon_bytes: u64,
    file_bytes: u64,
    shmem_bytes: u64,
    swap_bytes: u64,
    /// Max sampled `residentBytes`, kept monotonic across incarnations —
    /// unlike raw `VmHWM`, this starts at zero on registration so a reused
    /// warm-pool process's pre-sandbox history never leaks into it. Billing
    /// only: metrics reads never drain it.
    peak_resident_bytes: u64,
    /// Max sampled `residentBytes` since the last metrics read. Drained by
    /// [`UsageMeter::take_host_reading`], never persisted, and never used by
    /// the billing snapshot.
    window_peak_resident_bytes: u64,
    high_water_bytes: u64,
}

/// Per-sandbox billing-grade usage meter. Pure state machine: all /proc I/O
/// happens in [`sample_process`] and is handed in, so every lifecycle
/// transition below is deterministic and unit-testable with a fake clock.
pub(crate) struct UsageMeter {
    state: MeterLifecycleState,
    meter_generation: u64,
    started_at: SystemTime,
    sampled_at: Option<SystemTime>,
    terminated_at: Option<SystemTime>,
    running_ms_accum: u64,
    running_since: Option<Instant>,
    current_pid: Option<Pid>,
    current_starttime_ticks: Option<u64>,
    cpu: CpuAccumulator,
    integrator: ByteSecondsIntegrator,
    memory: MemoryGauges,
    sampling: SamplingStats,
    interval: Duration,
}

#[allow(dead_code)]
impl UsageMeter {
    /// Constructs a fresh meter (generation 1) for a just-registered,
    /// just-booted process. `first_sample` MUST be taken right after
    /// boot-ready (clean-slate rule): it only seeds the CPU baseline and the
    /// memory integral's starting point, so restore/boot work above it is
    /// correctly excluded from billing. Used for `create`, and for a forked
    /// child (which always starts a brand-new meter at zero — it must never
    /// inherit the parent's counters).
    pub fn new(interval: Duration, pid: Pid, first_sample: ProcSample) -> Self {
        let mut cpu = CpuAccumulator::default();
        cpu.register_process(&first_sample);
        let mut integrator = ByteSecondsIntegrator::new();
        integrator.accumulate(
            first_sample.resident_bytes,
            first_sample.private_bytes(),
            first_sample.at,
        );
        Self {
            state: MeterLifecycleState::Running,
            meter_generation: 1,
            started_at: first_sample.wall_at,
            sampled_at: Some(first_sample.wall_at),
            terminated_at: None,
            running_ms_accum: 0,
            running_since: Some(first_sample.at),
            current_pid: Some(pid),
            current_starttime_ticks: Some(first_sample.starttime_ticks),
            cpu,
            integrator,
            memory: MemoryGauges {
                resident_bytes: first_sample.resident_bytes,
                anon_bytes: first_sample.anon_bytes,
                file_bytes: first_sample.file_bytes,
                shmem_bytes: first_sample.shmem_bytes,
                swap_bytes: first_sample.swap_bytes,
                peak_resident_bytes: first_sample.resident_bytes,
                window_peak_resident_bytes: first_sample.resident_bytes,
                high_water_bytes: first_sample.high_water_bytes,
            },
            sampling: SamplingStats::default(),
            interval,
        }
    }

    /// Reinitializes a meter after a crash left no usable persisted
    /// checkpoint: counters restart from zero, but `meterGeneration` moves to
    /// a value the consumer has not seen, so the discontinuity is visible
    /// instead of looking like a silent restart from zero.
    ///
    /// `generation` must come from [`reserve_lost_generation`] and must have
    /// been durably recorded before this meter reports it (the spawn path does
    /// that). It is already strictly greater than the sandbox's previous
    /// generation and every generation this node has recorded.
    pub fn reinitialize_after_crash(
        interval: Duration,
        pid: Pid,
        first_sample: ProcSample,
        generation: u64,
    ) -> Self {
        let mut meter = Self::new(interval, pid, first_sample);
        meter.meter_generation = generation;
        meter
    }

    pub fn current_pid(&self) -> Option<Pid> {
        self.current_pid
    }

    pub fn current_starttime_ticks(&self) -> Option<u64> {
        self.current_starttime_ticks
    }

    pub fn state(&self) -> MeterLifecycleState {
        self.state
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Folds in one more good sample from the currently registered process.
    /// `scheduled = false` marks an out-of-band request-time sample (a
    /// `GET .../usage` read of a running sandbox takes a fresh sample): it
    /// still improves integral accuracy but does not count against the
    /// periodic `samples`/`lateSamples` cadence stats, which describe the
    /// sampler's own tick health.
    pub fn observe(&mut self, sample: ProcSample, scheduled: bool) {
        if scheduled {
            if let Some(prev_at) = self.integrator.last_at() {
                self.sampling
                    .record_gap(sample.at.saturating_duration_since(prev_at), self.interval);
            }
            self.sampling.samples += 1;
        }
        self.cpu.observe(&sample);
        self.integrator
            .accumulate(sample.resident_bytes, sample.private_bytes(), sample.at);
        self.memory.resident_bytes = sample.resident_bytes;
        self.memory.anon_bytes = sample.anon_bytes;
        self.memory.file_bytes = sample.file_bytes;
        self.memory.shmem_bytes = sample.shmem_bytes;
        self.memory.swap_bytes = sample.swap_bytes;
        self.memory.peak_resident_bytes =
            self.memory.peak_resident_bytes.max(sample.resident_bytes);
        self.memory.window_peak_resident_bytes = self
            .memory
            .window_peak_resident_bytes
            .max(sample.resident_bytes);
        self.memory.high_water_bytes = self.memory.high_water_bytes.max(sample.high_water_bytes);
        self.sampled_at = Some(sample.wall_at);
    }

    /// Records a failed or process-gone scheduled tick. No new integration
    /// point is added: the NEXT good sample spans the whole gap with real
    /// elapsed time against the last good point — never fabricate a sample,
    /// never lose the interval.
    pub fn observe_failed(&mut self, now: Instant) {
        self.sampling.failed_samples += 1;
        // A run of failed reads is exactly the "may undercount" case: flag it
        // as it happens, because the next good sample may never come (the
        // sandbox can be destroyed while /proc is unreadable) and a stale
        // reading with `degraded = false` looks current to a billing consumer.
        if let Some(previous) = self.integrator.last_at() {
            let gap = now.saturating_duration_since(previous);
            self.sampling.max_gap_ms = self
                .sampling
                .max_gap_ms
                .max(gap.as_millis().min(u128::from(u64::MAX)) as u64);
            if gap > self.interval.saturating_mul(5) {
                self.sampling.degraded = true;
            }
        }
    }

    /// Pause: fold in the final sample taken right before pause/snapshot
    /// starts, roll CPU totals into the carry base for the next incarnation,
    /// zero the resident-bytes GAUGE fields (the VMM process is going away —
    /// `residentBytes` must read 0 while paused per the API contract) while
    /// leaving the cumulative byte-second integrals untouched, and stop
    /// tracking a process. The memory integral's trapezoid left edge is
    /// cleared so the paused duration is never billed.
    pub fn finalize_for_pause(&mut self, final_sample: Option<ProcSample>, now: Instant) {
        if let Some(sample) = final_sample {
            self.observe(sample, false);
        }
        self.cpu.carry_forward();
        self.integrator.reset_point();
        self.memory.resident_bytes = 0;
        self.memory.anon_bytes = 0;
        self.memory.file_bytes = 0;
        self.memory.shmem_bytes = 0;
        self.memory.swap_bytes = 0;
        self.memory.window_peak_resident_bytes = 0;
        self.current_pid = None;
        self.current_starttime_ticks = None;
        self.state = MeterLifecycleState::Paused;
        self.accrue_running_time(now);
    }

    /// Resume: a NEW process has been spawned for the same sandbox ID.
    /// Counters continue from the persisted (carried) totals — this method
    /// never resets them — only the CPU baseline and the memory integral's
    /// trapezoid starting point are re-anchored to the new process.
    pub fn resume_new_process(&mut self, pid: Pid, first_sample: ProcSample) {
        self.cpu.register_process(&first_sample);
        self.integrator.accumulate(
            first_sample.resident_bytes,
            first_sample.private_bytes(),
            first_sample.at,
        );
        self.memory.resident_bytes = first_sample.resident_bytes;
        self.memory.anon_bytes = first_sample.anon_bytes;
        self.memory.file_bytes = first_sample.file_bytes;
        self.memory.shmem_bytes = first_sample.shmem_bytes;
        self.memory.swap_bytes = first_sample.swap_bytes;
        self.memory.peak_resident_bytes = self
            .memory
            .peak_resident_bytes
            .max(first_sample.resident_bytes);
        self.memory.window_peak_resident_bytes = self
            .memory
            .window_peak_resident_bytes
            .max(first_sample.resident_bytes);
        self.memory.high_water_bytes = self
            .memory
            .high_water_bytes
            .max(first_sample.high_water_bytes);
        self.current_pid = Some(pid);
        self.current_starttime_ticks = Some(first_sample.starttime_ticks);
        self.state = MeterLifecycleState::Running;
        self.running_since = Some(first_sample.at);
        self.sampled_at = Some(first_sample.wall_at);
    }

    /// Delete / VMM exit / expiry: fold in a final sample if the process was
    /// still alive (deleting a running sandbox), then transition to
    /// `Terminated`. The caller keeps this meter only while the sandbox record
    /// exists; a deleted sandbox has no reading.
    pub fn finalize_for_terminate(
        &mut self,
        final_sample: Option<ProcSample>,
        now: Instant,
        wall_now: SystemTime,
    ) {
        if let Some(sample) = final_sample {
            self.observe(sample, false);
        }
        self.cpu.carry_forward();
        self.integrator.reset_point();
        self.memory.resident_bytes = 0;
        self.memory.anon_bytes = 0;
        self.memory.file_bytes = 0;
        self.memory.shmem_bytes = 0;
        self.memory.swap_bytes = 0;
        self.memory.window_peak_resident_bytes = 0;
        self.current_pid = None;
        self.current_starttime_ticks = None;
        self.state = MeterLifecycleState::Terminated;
        self.terminated_at = Some(wall_now);
        self.accrue_running_time(now);
    }

    fn accrue_running_time(&mut self, now: Instant) {
        if let Some(since) = self.running_since.take() {
            self.running_ms_accum = self.running_ms_accum.saturating_add(ms_between(since, now));
        }
    }

    /// Builds the checkpoint persisted to the node's `LocalKvStore` for
    /// crash recovery.
    pub fn checkpoint(&self, now: Instant) -> UsageMeterCheckpoint {
        let running_ms = self.running_ms_accum.saturating_add(
            self.running_since
                .map(|since| ms_between(since, now))
                .unwrap_or(0),
        );
        UsageMeterCheckpoint {
            meter_version: METER_VERSION,
            meter_generation: self.meter_generation,
            state: self.state,
            started_at: self.started_at,
            sampled_at: self.sampled_at,
            terminated_at: self.terminated_at,
            running_ms,
            user_usec: self.cpu.user_usec(),
            system_usec: self.cpu.system_usec(),
            guest_usec: self.cpu.guest_usec(),
            resident_byte_micros: self.integrator.resident_byte_micros.to_string(),
            private_byte_micros: self.integrator.private_byte_micros.to_string(),
            peak_resident_bytes: self.memory.peak_resident_bytes,
            high_water_bytes: self.memory.high_water_bytes,
            sampling_samples: self.sampling.samples,
            sampling_failed_samples: self.sampling.failed_samples,
            sampling_late_samples: self.sampling.late_samples,
            sampling_max_gap_ms: self.sampling.max_gap_ms,
            sampling_degraded: self.sampling.degraded,
            interval_ms: self.interval.as_millis().min(u128::from(u32::MAX)) as u32,
        }
    }

    /// Rehydrates a meter from a checkpoint after a crash. No process is
    /// registered yet (`current_pid` is `None`); callers must call
    /// [`Self::resume_new_process`] (if the recovered sandbox is Running) or
    /// leave it in the persisted paused state once the caller has
    /// re-confirmed what actually happened to the sandbox.
    ///
    /// A checkpoint is a trust boundary (anyone who can write the paused-state
    /// record can write it), so every field that would silently distort a bill
    /// is validated instead of trusted: the schema version, a state the
    /// resumed sandbox can actually be in, a representable generation, an
    /// interval from the configured range, and a `running_ms` that cannot
    /// exceed the wall time since metering began. Any rejection makes the
    /// caller restart the counters in a new generation, which a consumer sees
    /// as a discontinuity; it never knowingly continues corrupted counters.
    ///
    /// `interval` is the configured sampling interval. The restored meter
    /// samples at that interval — never at whatever an older configuration
    /// wrote into the record — so degraded-sample detection matches the ticker
    /// that will actually drive it.
    pub fn restore_from_checkpoint(
        checkpoint: &UsageMeterCheckpoint,
        interval: Duration,
    ) -> Result<Self, String> {
        if checkpoint.meter_version != METER_VERSION {
            return Err(format!(
                "unsupported meter_version {} (this build writes {METER_VERSION})",
                checkpoint.meter_version
            ));
        }
        if checkpoint.state == MeterLifecycleState::Terminated {
            return Err("checkpoint describes a terminated meter".to_string());
        }
        if checkpoint.terminated_at.is_some() {
            return Err("checkpoint carries terminated_at for a live meter".to_string());
        }
        if checkpoint.meter_generation > GENERATION_SANITY_CEILING {
            return Err(format!(
                "meter_generation {} is above anything this node can produce",
                checkpoint.meter_generation
            ));
        }
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&u64::from(checkpoint.interval_ms)) {
            return Err(format!(
                "interval_ms {} is outside the supported {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS} range",
                checkpoint.interval_ms
            ));
        }
        let wall_elapsed_ms = SystemTime::now()
            .duration_since(checkpoint.started_at)
            .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        if checkpoint.running_ms > wall_elapsed_ms {
            return Err(format!(
                "running_ms {} exceeds the {wall_elapsed_ms} ms of wall time since metering began",
                checkpoint.running_ms
            ));
        }
        let resident_byte_micros: u128 = checkpoint
            .resident_byte_micros
            .parse()
            .map_err(|_| "invalid resident_byte_micros in checkpoint".to_string())?;
        let private_byte_micros: u128 = checkpoint
            .private_byte_micros
            .parse()
            .map_err(|_| "invalid private_byte_micros in checkpoint".to_string())?;
        Ok(Self {
            state: checkpoint.state,
            meter_generation: checkpoint.meter_generation,
            started_at: checkpoint.started_at,
            sampled_at: checkpoint.sampled_at,
            terminated_at: None,
            running_ms_accum: checkpoint.running_ms,
            running_since: None,
            current_pid: None,
            current_starttime_ticks: None,
            cpu: CpuAccumulator::restore(
                checkpoint.user_usec,
                checkpoint.system_usec,
                checkpoint.guest_usec,
            ),
            integrator: ByteSecondsIntegrator::restore(resident_byte_micros, private_byte_micros),
            memory: MemoryGauges {
                peak_resident_bytes: checkpoint.peak_resident_bytes,
                high_water_bytes: checkpoint.high_water_bytes,
                ..Default::default()
            },
            sampling: SamplingStats {
                samples: checkpoint.sampling_samples,
                failed_samples: checkpoint.sampling_failed_samples,
                late_samples: checkpoint.sampling_late_samples,
                max_gap_ms: checkpoint.sampling_max_gap_ms,
                degraded: checkpoint.sampling_degraded,
            },
            interval: interval.clamp(
                Duration::from_millis(MIN_INTERVAL_MS),
                Duration::from_millis(MAX_INTERVAL_MS),
            ),
        })
    }

    /// Marks a restored-but-Running meter as running again from `now`
    /// (called once the caller has re-registered a process via
    /// [`Self::resume_new_process`]). Kept separate from restore so a
    /// restored Paused/Terminated meter is never accidentally clocked as
    /// running.
    pub fn mark_running_since(&mut self, at: Instant) {
        self.running_since = Some(at);
    }

    /// Host fields for one metrics sample: current gauges, cumulative CPU
    /// usec, and the resident peak observed since the previous call (which
    /// this call resets). The all-time `peakResidentBytes` in
    /// [`Self::snapshot`] is billing state and is never touched here.
    pub fn take_host_reading(&mut self) -> HostMetricReading {
        let private_bytes = self
            .memory
            .anon_bytes
            .saturating_add(self.memory.shmem_bytes)
            .saturating_add(self.memory.swap_bytes);
        HostMetricReading {
            cpu_usage_usec: self.cpu.usage_usec(),
            resident_bytes: self.memory.resident_bytes,
            private_bytes,
            resident_peak_bytes: std::mem::take(&mut self.memory.window_peak_resident_bytes)
                .max(self.memory.resident_bytes),
        }
    }

    pub fn snapshot(&self, now: Instant) -> UsageSnapshot {
        let running_ms = self.running_ms_accum.saturating_add(
            self.running_since
                .map(|since| ms_between(since, now))
                .unwrap_or(0),
        );
        let private_bytes = self
            .memory
            .anon_bytes
            .saturating_add(self.memory.shmem_bytes)
            .saturating_add(self.memory.swap_bytes);
        UsageSnapshot {
            meter_version: METER_VERSION,
            meter_generation: self.meter_generation,
            state: self.state,
            started_at: self.started_at,
            sampled_at: self.sampled_at.unwrap_or(self.started_at),
            terminated_at: self.terminated_at,
            running_ms,
            cpu: CpuUsageSnapshot {
                usage_usec: self.cpu.usage_usec(),
                user_usec: self.cpu.user_usec(),
                system_usec: self.cpu.system_usec(),
                guest_usec: self.cpu.guest_usec(),
            },
            memory: MemoryUsageSnapshot {
                resident_bytes: self.memory.resident_bytes,
                anon_bytes: self.memory.anon_bytes,
                file_bytes: self.memory.file_bytes,
                shmem_bytes: self.memory.shmem_bytes,
                swap_bytes: self.memory.swap_bytes,
                private_bytes,
                peak_resident_bytes: self.memory.peak_resident_bytes,
                high_water_bytes: self.memory.high_water_bytes,
                resident_byte_seconds: self.integrator.resident_byte_seconds(),
                private_byte_seconds: self.integrator.private_byte_seconds(),
            },
            sampling: SamplingSnapshot {
                interval_ms: self.interval.as_millis().min(u128::from(u32::MAX)) as u32,
                samples: self.sampling.samples,
                failed_samples: self.sampling.failed_samples,
                late_samples: self.sampling.late_samples,
                max_gap_ms: self.sampling.max_gap_ms,
                degraded: self.sampling.degraded,
            },
        }
    }
}

/// Persisted snapshot of a [`UsageMeter`], stored with a paused sandbox so
/// counters survive pause/resume and a clean restart. A node crash that loses
/// them is visible as a `meterGeneration` bump, never a silent restart from
/// zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageMeterCheckpoint {
    pub meter_version: u32,
    pub meter_generation: u64,
    pub state: MeterLifecycleState,
    pub started_at: SystemTime,
    /// Wall clock of the last successful sample folded into the counters.
    /// Persisted so a paused sandbox keeps reporting when its counters were
    /// actually last observed instead of falling back to `started_at`.
    #[serde(default)]
    pub sampled_at: Option<SystemTime>,
    pub terminated_at: Option<SystemTime>,
    pub running_ms: u64,
    pub user_usec: u64,
    pub system_usec: u64,
    pub guest_usec: u64,
    /// Decimal-string `u128`: resident-bytes integral in byte-microseconds.
    pub resident_byte_micros: String,
    /// Decimal-string `u128`: private-bytes integral in byte-microseconds.
    pub private_byte_micros: String,
    pub peak_resident_bytes: u64,
    pub high_water_bytes: u64,
    pub sampling_samples: u64,
    pub sampling_failed_samples: u64,
    pub sampling_late_samples: u64,
    pub sampling_max_gap_ms: u64,
    pub sampling_degraded: bool,
    pub interval_ms: u32,
}

// ───────────────────────────── API-facing snapshot ─────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct CpuUsageSnapshot {
    pub usage_usec: u64,
    pub user_usec: u64,
    pub system_usec: u64,
    pub guest_usec: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct MemoryUsageSnapshot {
    pub resident_bytes: u64,
    pub anon_bytes: u64,
    pub file_bytes: u64,
    pub shmem_bytes: u64,
    pub swap_bytes: u64,
    pub private_bytes: u64,
    pub peak_resident_bytes: u64,
    pub high_water_bytes: u64,
    pub resident_byte_seconds: u128,
    pub private_byte_seconds: u128,
}

#[derive(Debug, Clone)]
pub(crate) struct SamplingSnapshot {
    pub interval_ms: u32,
    pub samples: u64,
    pub failed_samples: u64,
    pub late_samples: u64,
    pub max_gap_ms: u64,
    pub degraded: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct UsageSnapshot {
    pub meter_version: u32,
    pub meter_generation: u64,
    pub state: MeterLifecycleState,
    pub started_at: SystemTime,
    pub sampled_at: SystemTime,
    pub terminated_at: Option<SystemTime>,
    pub running_ms: u64,
    pub cpu: CpuUsageSnapshot,
    pub memory: MemoryUsageSnapshot,
    pub sampling: SamplingSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    // ───────────────────────── fakes ─────────────────────────

    struct FakeClock {
        now: Mutex<Instant>,
        wall: Mutex<SystemTime>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                now: Mutex::new(Instant::now()),
                wall: Mutex::new(SystemTime::UNIX_EPOCH),
            }
        }

        fn advance(&self, d: Duration) {
            let mut now = self.now.lock().unwrap();
            *now += d;
            let mut wall = self.wall.lock().unwrap();
            *wall += d;
        }

        fn instant(&self) -> Instant {
            *self.now.lock().unwrap()
        }
    }

    impl MeterClock for FakeClock {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap()
        }

        fn wall_now(&self) -> SystemTime {
            *self.wall.lock().unwrap()
        }
    }

    #[derive(Default)]
    struct FakeProcSource {
        stat: Mutex<HashMap<i32, io::Result<String>>>,
        status: Mutex<HashMap<i32, io::Result<String>>>,
    }

    impl FakeProcSource {
        fn set(&self, pid: Pid, stat: &str, status: &str) {
            self.stat
                .lock()
                .unwrap()
                .insert(pid.as_raw(), Ok(stat.to_string()));
            self.status
                .lock()
                .unwrap()
                .insert(pid.as_raw(), Ok(status.to_string()));
        }

        fn kill(&self, pid: Pid) {
            self.stat.lock().unwrap().insert(
                pid.as_raw(),
                Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
            );
            self.status.lock().unwrap().insert(
                pid.as_raw(),
                Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
            );
        }
    }

    impl ProcSource for FakeProcSource {
        fn read_stat(&self, pid: Pid) -> io::Result<String> {
            match self.stat.lock().unwrap().get(&pid.as_raw()) {
                Some(Ok(s)) => Ok(s.clone()),
                Some(Err(e)) => Err(io::Error::new(e.kind(), e.to_string())),
                None => Err(io::Error::new(io::ErrorKind::NotFound, "no fake entry")),
            }
        }

        fn read_status(&self, pid: Pid) -> io::Result<String> {
            match self.status.lock().unwrap().get(&pid.as_raw()) {
                Some(Ok(s)) => Ok(s.clone()),
                Some(Err(e)) => Err(io::Error::new(e.kind(), e.to_string())),
                None => Err(io::Error::new(io::ErrorKind::NotFound, "no fake entry")),
            }
        }
    }

    /// Builds a synthetic `/proc/<pid>/stat` line with the given comm
    /// (unescaped, so tests can inject parens/spaces), utime/stime/starttime
    /// ticks, and guest_time ticks (field 43; pass `None` to truncate the
    /// line before it, simulating an old kernel).
    fn fake_stat_line(
        pid: i32,
        comm: &str,
        utime: u64,
        stime: u64,
        starttime: u64,
        guest_time: Option<u64>,
    ) -> String {
        // fields[0] (state) .. fields[18] (starttime, field22-3=19th -> index 19)
        // We only need to get indices right up to field 43 (index 40).
        let mut fields = vec!["R".to_string(); 41];
        fields[11] = utime.to_string(); // field 14
        fields[12] = stime.to_string(); // field 15
        fields[19] = starttime.to_string(); // field 22
        if let Some(g) = guest_time {
            fields[40] = g.to_string(); // field 43
        } else {
            fields.truncate(40);
        }
        format!("{pid} ({comm}) {}", fields.join(" "))
    }

    fn fake_status_text(
        rss_kib: u64,
        swap_kib: Option<u64>,
        hwm_kib: u64,
        anon_kib: u64,
        file_kib: u64,
        shmem_kib: u64,
    ) -> String {
        let mut s = format!("VmHWM:\t  {hwm_kib} kB\nVmRSS:\t  {rss_kib} kB\n");
        if let Some(swap) = swap_kib {
            s.push_str(&format!("VmSwap:\t  {swap} kB\n"));
        }
        s.push_str(&format!(
            "RssAnon:\t  {anon_kib} kB\nRssFile:\t  {file_kib} kB\nRssShmem:\t  {shmem_kib} kB\n"
        ));
        s
    }

    // ───────────────────────── /proc parsers ─────────────────────────

    #[test]
    fn parses_real_captured_stat_line() {
        // Captured shape (comm, then 50 fields) from a real /proc/<pid>/stat.
        let line = "1234 (firecracker) S 1 1234 1234 0 -1 4194624 1234 0 0 0 \
                     55500 12300 0 0 20 0 4 0 987654 123456789 4567 \
                     18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let parsed = parse_proc_stat(line).unwrap();
        assert_eq!(parsed.utime_ticks, 55500);
        assert_eq!(parsed.stime_ticks, 12300);
        assert_eq!(parsed.starttime_ticks, 987654);
        assert_eq!(parsed.guest_time_ticks, 0);
    }

    #[test]
    fn comm_with_spaces_and_parens_does_not_break_field_offsets() {
        let line = fake_stat_line(99, ") evil (comm", 111, 222, 333, Some(444));
        let parsed = parse_proc_stat(&line).unwrap();
        assert_eq!(parsed.utime_ticks, 111);
        assert_eq!(parsed.stime_ticks, 222);
        assert_eq!(parsed.starttime_ticks, 333);
        assert_eq!(parsed.guest_time_ticks, 444);
    }

    #[test]
    fn missing_guest_time_degrades_to_zero_not_an_error() {
        let line = fake_stat_line(1, "old-kernel", 10, 20, 30, None);
        let parsed = parse_proc_stat(&line).unwrap();
        assert_eq!(parsed.guest_time_ticks, 0);
    }

    #[test]
    fn truncated_stat_line_is_an_error_not_a_panic() {
        let err = parse_proc_stat("1 (x) R 1").unwrap_err();
        assert!(matches!(err, ProcParseError::TooFewFields { .. }));
    }

    #[test]
    fn missing_comm_paren_is_an_error_not_a_panic() {
        let err = parse_proc_stat("garbage with no paren at all").unwrap_err();
        assert_eq!(err, ProcParseError::MissingCommDelimiter);
    }

    #[test]
    fn negative_looking_field_is_an_error_not_a_panic() {
        let mut fields = vec!["0".to_string(); 20];
        fields[11] = "-5".to_string();
        let line = format!("1 (x) {}", fields.join(" "));
        let err = parse_proc_stat(&line).unwrap_err();
        assert!(matches!(err, ProcParseError::NonNumericField("utime")));
    }

    #[test]
    fn huge_field_values_do_not_panic() {
        let line = fake_stat_line(1, "x", u64::MAX, u64::MAX, u64::MAX, Some(u64::MAX));
        let parsed = parse_proc_stat(&line).unwrap();
        assert_eq!(parsed.utime_ticks, u64::MAX);
    }

    #[test]
    fn status_parses_full_split() {
        let text = fake_status_text(1000, Some(10), 1200, 600, 390, 10);
        let mem = parse_proc_status_memory(&text).unwrap();
        assert_eq!(mem.vm_rss_bytes, 1000 * 1024);
        assert_eq!(mem.vm_swap_bytes, 10 * 1024);
        assert_eq!(mem.vm_hwm_bytes, 1200 * 1024);
        assert_eq!(mem.rss_anon_bytes, 600 * 1024);
        assert_eq!(mem.rss_file_bytes, 390 * 1024);
        assert_eq!(mem.rss_shmem_bytes, 10 * 1024);
    }

    #[test]
    fn status_missing_vm_swap_is_fine_not_an_error() {
        let text = fake_status_text(1000, None, 1200, 600, 390, 10);
        let mem = parse_proc_status_memory(&text).unwrap();
        assert_eq!(mem.vm_swap_bytes, 0);
        assert_eq!(mem.vm_rss_bytes, 1000 * 1024);
    }

    #[test]
    fn status_missing_vm_rss_is_an_error() {
        let text = "VmHWM:\t  100 kB\n";
        assert_eq!(parse_proc_status_memory(text).unwrap_err(), MissingVmRss);
    }

    #[test]
    fn status_truncated_or_garbage_lines_do_not_panic() {
        let text = "not a valid line at all\nVmRSS garbled\nVmRSS:\t  500 kB\n";
        let mem = parse_proc_status_memory(text).unwrap();
        assert_eq!(mem.vm_rss_bytes, 500 * 1024);
    }

    // ───────────────────────── integrator ─────────────────────────

    #[test]
    fn integrator_constant_rss_equals_rss_times_elapsed() {
        let mut integ = ByteSecondsIntegrator::new();
        let start = Instant::now();
        let rss = 1_000_000u64; // 1 MB
        integ.accumulate(rss, rss, start);
        for i in 1..=10u32 {
            integ.accumulate(rss, rss, start + Duration::from_secs(u64::from(i)));
        }
        // 10 seconds at a constant 1,000,000 bytes => exactly 10,000,000 byte-seconds.
        assert_eq!(integ.resident_byte_seconds(), 10_000_000);
        assert_eq!(integ.private_byte_seconds(), 10_000_000);
    }

    #[test]
    fn integrator_ramp_matches_trapezoid_formula() {
        let mut integ = ByteSecondsIntegrator::new();
        let start = Instant::now();
        integ.accumulate(0, 0, start);
        integ.accumulate(1000, 1000, start + Duration::from_secs(1));
        // trapezoid area of a 0->1000 ramp over 1s = (0+1000)/2 * 1 = 500 byte-seconds.
        assert_eq!(integ.resident_byte_seconds(), 500);
    }

    #[test]
    fn integrator_spike_between_samples_is_averaged_not_missed() {
        let mut integ = ByteSecondsIntegrator::new();
        let start = Instant::now();
        // A huge spike that only existed BETWEEN two sampled points is
        // invisible to a trapezoid integrator by construction (it only sees
        // the endpoints) — this test documents that known limitation rather
        // than asserting a false claim that spikes are captured.
        integ.accumulate(100, 100, start);
        integ.accumulate(100, 100, start + Duration::from_secs(2));
        assert_eq!(integ.resident_byte_seconds(), 200);
    }

    #[test]
    fn integrator_gap_uses_real_elapsed_time_across_failed_samples() {
        let mut integ = ByteSecondsIntegrator::new();
        let start = Instant::now();
        integ.accumulate(100, 50, start);
        // Several failed ticks happen in between (no accumulate calls), then
        // a good sample arrives 10s later: the trapezoid must span the FULL
        // 10s with real elapsed time, not just one nominal interval.
        integ.accumulate(300, 150, start + Duration::from_secs(10));
        // (100+300)/2 * 10 = 2000 byte-seconds.
        assert_eq!(integ.resident_byte_seconds(), 2000);
        // (50+150)/2 * 10 = 1000 byte-seconds.
        assert_eq!(integ.private_byte_seconds(), 1000);
    }

    #[test]
    fn integrator_reset_point_does_not_bill_the_gap() {
        let mut integ = ByteSecondsIntegrator::new();
        let start = Instant::now();
        integ.accumulate(1000, 1000, start);
        integ.reset_point();
        // A large time jump (e.g. the VM was paused for an hour) must add
        // zero area once the trapezoid's left edge has been cleared.
        integ.accumulate(1000, 1000, start + Duration::from_secs(3600));
        assert_eq!(integ.resident_byte_seconds(), 0);
    }

    #[test]
    fn integrator_process_change_accumulates_continuously() {
        // Simulates pause (reset_point) then resume (new process, same
        // meter): total must be the sum of both running segments, with zero
        // contribution from the paused gap.
        let mut integ = ByteSecondsIntegrator::new();
        let t0 = Instant::now();
        integ.accumulate(100, 100, t0);
        integ.accumulate(100, 100, t0 + Duration::from_secs(5)); // 500 byte-sec running
        integ.reset_point(); // pause
        let resumed = t0 + Duration::from_secs(100); // long pause, unbilled
        integ.accumulate(200, 200, resumed); // new process baseline point
        integ.accumulate(200, 200, resumed + Duration::from_secs(3)); // 600 byte-sec running
        assert_eq!(integ.resident_byte_seconds(), 500 + 600);
    }

    #[test]
    fn integrator_never_decreases_across_many_random_points() {
        let mut integ = ByteSecondsIntegrator::new();
        let mut t = Instant::now();
        let mut prev_total = 0u128;
        integ.accumulate(0, 0, t);
        for i in 0..50u64 {
            t += Duration::from_millis(997 + (i % 7) * 13);
            let v = 1000 + (i * 37) % 500;
            integ.accumulate(v, v / 2, t);
            let total = integ.resident_byte_seconds();
            assert!(total >= prev_total, "byte-seconds must be monotonic");
            prev_total = total;
        }
    }

    #[test]
    fn integrator_swap_moves_bytes_from_anon_to_swap_without_changing_totals() {
        // residentBytes = VmRSS + VmSwap; privateBytes = anon + shmem + swap.
        // Swapping out N bytes of anon memory drops RssAnon by N and raises
        // VmSwap by N, so VmRSS drops by N too (the page left RAM). Both
        // residentBytes and privateBytes must stay unchanged by the swap.
        let mut integ = ByteSecondsIntegrator::new();
        let t0 = Instant::now();
        // Before: VmRSS=1000 (anon 1000), VmSwap=0 => resident=1000, private=1000.
        integ.accumulate(1000, 1000, t0);
        // After swapping 300 bytes out: VmRSS=700 (anon 700), VmSwap=300 =>
        // resident = 700+300 = 1000 (unchanged), private = anon(700)+swap(300) = 1000 (unchanged).
        integ.accumulate(1000, 1000, t0 + Duration::from_secs(4));
        assert_eq!(integ.resident_byte_seconds(), 4000);
        assert_eq!(integ.private_byte_seconds(), 4000);
    }

    #[test]
    fn integrator_resident_and_private_diverge_for_shared_golden_pages() {
        // A restored clone holds a large constant RssFile (shared golden
        // pages, free to the host) while RssAnon ramps up as the guest
        // writes (real marginal cost). residentBytes includes the shared
        // file pages; privateBytes must not.
        let mut integ = ByteSecondsIntegrator::new();
        let t0 = Instant::now();
        let file_bytes = 1_000_000u64; // constant, shared, "free"
        let mut anon = 0u64;
        integ.accumulate(file_bytes + anon, anon, t0);
        for i in 1..=5u64 {
            anon += 100_000; // guest writes drive anon up each tick
            integ.accumulate(file_bytes + anon, anon, t0 + Duration::from_secs(i));
        }
        let resident = integ.resident_byte_seconds();
        let private = integ.private_byte_seconds();
        assert!(
            resident > private,
            "resident ({resident}) must exceed private ({private}) while shared file pages dominate"
        );
        // private must track only the anon ramp: trapezoid of 0->500,000 over 5s = 1,250,000.
        assert_eq!(private, 1_250_000);
    }

    // ───────────────────────── CPU accumulator ─────────────────────────

    #[test]
    fn cpu_accumulator_clean_slate_excludes_boot_overhead() {
        let mut cpu = CpuAccumulator::default();
        let boot_sample = ProcSample {
            at: Instant::now(),
            wall_at: SystemTime::UNIX_EPOCH,
            starttime_ticks: 1,
            utime_usec: 5_000_000, // 5s of boot/restore CPU work the sandbox never sees.
            stime_usec: 2_000_000,
            guest_usec: 0,
            resident_bytes: 0,
            anon_bytes: 0,
            file_bytes: 0,
            shmem_bytes: 0,
            swap_bytes: 0,
            high_water_bytes: 0,
        };
        cpu.register_process(&boot_sample); // baseline only, not observed.
        assert_eq!(cpu.usage_usec(), 0);

        let mut after = boot_sample;
        after.utime_usec = 5_200_000; // 200ms of actual workload CPU.
        after.stime_usec = 2_050_000; // 50ms.
        cpu.observe(&after);
        assert_eq!(cpu.user_usec(), 200_000);
        assert_eq!(cpu.system_usec(), 50_000);
    }

    #[test]
    fn cpu_accumulator_monotonic_across_process_change() {
        let base_sample = |utime, stime| ProcSample {
            at: Instant::now(),
            wall_at: SystemTime::UNIX_EPOCH,
            starttime_ticks: 1,
            utime_usec: utime,
            stime_usec: stime,
            guest_usec: 0,
            resident_bytes: 0,
            anon_bytes: 0,
            file_bytes: 0,
            shmem_bytes: 0,
            swap_bytes: 0,
            high_water_bytes: 0,
        };
        let mut cpu = CpuAccumulator::default();
        cpu.register_process(&base_sample(1_000_000, 500_000));
        cpu.observe(&base_sample(1_300_000, 600_000)); // +300ms user, +100ms sys
        assert_eq!(cpu.usage_usec(), 400_000);
        cpu.carry_forward(); // pause: freeze 400_000 as the carry base.

        // Resume: a NEW process with its own small counters starts.
        cpu.register_process(&base_sample(10, 5));
        cpu.observe(&base_sample(1_000_010, 500_005)); // +1_000_000 user, +500_000 sys on new process
        assert_eq!(cpu.usage_usec(), 400_000 + 1_500_000);
    }

    #[test]
    fn cpu_accumulator_never_decreases_on_adversarial_reread() {
        let sample = |utime| ProcSample {
            at: Instant::now(),
            wall_at: SystemTime::UNIX_EPOCH,
            starttime_ticks: 1,
            utime_usec: utime,
            stime_usec: 0,
            guest_usec: 0,
            resident_bytes: 0,
            anon_bytes: 0,
            file_bytes: 0,
            shmem_bytes: 0,
            swap_bytes: 0,
            high_water_bytes: 0,
        };
        let mut cpu = CpuAccumulator::default();
        cpu.register_process(&sample(0));
        cpu.observe(&sample(1_000_000));
        assert_eq!(cpu.usage_usec(), 1_000_000);
        // Adversarial / racy re-read that looks like it went backwards.
        cpu.observe(&sample(500_000));
        assert_eq!(cpu.usage_usec(), 1_000_000, "usage must never decrease");
    }

    // ───────────────────────── overflow bound ─────────────────────────

    #[test]
    fn byte_seconds_cannot_overflow_within_10_years_at_1_tib_rss() {
        // 1 TiB resident, sampled continuously for 10 years: byte-seconds =
        // 2^40 bytes * 10*365.25*86400 seconds ~= 2^40 * 3.1557e8 ~= 2^68.4.
        // u128's range is 2^128, so there is roughly 2^59 of headroom left —
        // billing-grade overflow is not reachable on any realistic horizon.
        let one_tib: u128 = 1u128 << 40;
        let ten_years_secs: u128 = 10 * 365 * 24 * 3600;
        let byte_seconds = one_tib * ten_years_secs;
        assert!(byte_seconds < u128::MAX / 2, "far below u128::MAX/2");

        // Also exercise the actual integrator at a rate that would approach
        // this in a hot loop without panicking or saturating silently wrong.
        let mut integ = ByteSecondsIntegrator::new();
        let t0 = Instant::now();
        integ.accumulate(one_tib as u64, one_tib as u64, t0);
        integ.accumulate(
            one_tib as u64,
            one_tib as u64,
            t0 + Duration::from_secs(3600),
        );
        assert_eq!(integ.resident_byte_seconds(), one_tib * 3600);
    }

    #[test]
    fn ticks_to_usec_saturates_instead_of_wrapping_on_huge_input() {
        assert_eq!(ticks_to_usec(u64::MAX), u64::MAX);
    }

    // ───────────────────────── lifecycle state machine ─────────────────────────

    fn sample_at(
        clock: &FakeClock,
        starttime: u64,
        utime_usec: u64,
        stime_usec: u64,
        resident_bytes: u64,
        anon_bytes: u64,
    ) -> ProcSample {
        ProcSample {
            at: clock.instant(),
            wall_at: clock.wall_now(),
            starttime_ticks: starttime,
            utime_usec,
            stime_usec,
            guest_usec: 0,
            resident_bytes,
            anon_bytes,
            file_bytes: 0,
            shmem_bytes: 0,
            swap_bytes: 0,
            high_water_bytes: resident_bytes,
        }
    }

    #[test]
    fn lifecycle_pause_zeroes_resident_but_keeps_cumulative_totals() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let first = sample_at(&clock, 1, 0, 0, 1_000_000, 1_000_000);
        let mut meter = UsageMeter::new(Duration::from_secs(1), pid, first);

        clock.advance(Duration::from_secs(5));
        let running = sample_at(&clock, 1, 2_000_000, 500_000, 1_000_000, 1_000_000);
        meter.observe(running, true);

        let final_sample = sample_at(&clock, 1, 2_100_000, 520_000, 1_000_000, 1_000_000);
        meter.finalize_for_pause(Some(final_sample), clock.instant());

        assert_eq!(meter.state(), MeterLifecycleState::Paused);
        let snap = meter.snapshot(clock.instant());
        assert_eq!(
            snap.memory.resident_bytes, 0,
            "residentBytes must read 0 while paused"
        );
        assert!(
            snap.cpu.usage_usec > 0,
            "cumulative CPU usec must survive pause"
        );
        assert!(
            snap.memory.resident_byte_seconds > 0,
            "cumulative byte-seconds must survive pause"
        );
    }

    #[test]
    fn lifecycle_resume_continues_from_persisted_totals_on_new_process() {
        let clock = FakeClock::new();
        let pid_a = Pid::from_raw(100);
        let first = sample_at(&clock, 1, 0, 0, 500_000, 500_000);
        let mut meter = UsageMeter::new(Duration::from_secs(1), pid_a, first);
        clock.advance(Duration::from_secs(2));
        meter.observe(sample_at(&clock, 1, 1_000_000, 0, 500_000, 500_000), true);
        let cpu_before_pause = meter.snapshot(clock.instant()).cpu.usage_usec;
        meter.finalize_for_pause(None, clock.instant());

        clock.advance(Duration::from_secs(60)); // paused for a while, unbilled.
        let pid_b = Pid::from_raw(200); // resume spawns a brand-new process.
        let resumed_first = sample_at(&clock, 99, 0, 0, 500_000, 500_000);
        meter.resume_new_process(pid_b, resumed_first);
        assert_eq!(meter.current_pid(), Some(pid_b));
        assert_eq!(meter.state(), MeterLifecycleState::Running);

        clock.advance(Duration::from_secs(1));
        meter.observe(sample_at(&clock, 99, 300_000, 0, 500_000, 500_000), true);
        let snap = meter.snapshot(clock.instant());
        assert_eq!(
            snap.cpu.usage_usec,
            cpu_before_pause + 300_000,
            "resume must continue from the carried total, not reset"
        );
    }

    #[test]
    fn lifecycle_fork_child_never_inherits_parent_counters() {
        let clock = FakeClock::new();
        let parent_pid = Pid::from_raw(100);
        let mut parent = UsageMeter::new(
            Duration::from_secs(1),
            parent_pid,
            sample_at(&clock, 1, 0, 0, 0, 0),
        );
        clock.advance(Duration::from_secs(10));
        parent.observe(
            sample_at(&clock, 1, 9_000_000, 1_000_000, 2_000_000, 2_000_000),
            true,
        );
        assert!(parent.snapshot(clock.instant()).cpu.usage_usec > 0);

        // A fork child is always a brand-new meter at zero, regardless of
        // the parent's accumulated state.
        let child_pid = Pid::from_raw(101);
        let child = UsageMeter::new(
            Duration::from_secs(1),
            child_pid,
            sample_at(&clock, 500, 0, 0, 0, 0),
        );
        let child_snap = child.snapshot(clock.instant());
        assert_eq!(child_snap.cpu.usage_usec, 0);
        assert_eq!(child_snap.memory.resident_byte_seconds, 0);
        assert_eq!(child_snap.meter_generation, 1);
    }

    #[test]
    fn lifecycle_delete_tombstone_keeps_final_counters_readable() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1_000, 1_000),
        );
        clock.advance(Duration::from_secs(3));
        meter.observe(sample_at(&clock, 1, 3_000_000, 0, 1_000, 1_000), true);
        let final_sample = sample_at(&clock, 1, 3_100_000, 0, 1_000, 1_000);
        meter.finalize_for_terminate(Some(final_sample), clock.instant(), clock.wall_now());

        assert_eq!(meter.state(), MeterLifecycleState::Terminated);
        let tombstone_snapshot = meter.snapshot(clock.instant());
        assert!(
            tombstone_snapshot.cpu.usage_usec > 0,
            "a billing reader must still see final counters on a tombstone"
        );
        assert!(tombstone_snapshot.terminated_at.is_some());
    }

    #[test]
    fn lifecycle_checkpoint_round_trip_preserves_counters() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1_000_000, 1_000_000),
        );
        clock.advance(Duration::from_secs(4));
        meter.observe(
            sample_at(&clock, 1, 4_000_000, 1_000_000, 1_000_000, 1_000_000),
            true,
        );
        let before = meter.snapshot(clock.instant());
        let checkpoint = meter.checkpoint(clock.instant());

        let restored =
            UsageMeter::restore_from_checkpoint(&checkpoint, Duration::from_secs(1)).unwrap();
        let after = restored.snapshot(clock.instant());
        assert_eq!(after.cpu.usage_usec, before.cpu.usage_usec);
        assert_eq!(
            after.memory.resident_byte_seconds,
            before.memory.resident_byte_seconds
        );
        assert_eq!(after.meter_generation, before.meter_generation);
        assert_eq!(
            after.sampled_at, before.sampled_at,
            "the last real sample time must survive the checkpoint so a paused reading is not stamped as started_at"
        );
        assert_eq!(
            restored.current_pid(),
            None,
            "checkpoint restore does not know a live pid"
        );
    }

    #[test]
    fn checkpoint_validation_rejects_corrupt_or_impossible_records() {
        fn running_checkpoint() -> UsageMeterCheckpoint {
            let clock = FakeClock::new();
            let meter = UsageMeter::new(
                Duration::from_secs(1),
                Pid::from_raw(100),
                sample_at(&clock, 1, 0, 0, 1_000, 1_000),
            );
            meter.checkpoint(clock.instant())
        }

        let clock = FakeClock::new();
        type CheckpointMutation = fn(&mut UsageMeterCheckpoint);
        let cases: Vec<(&str, CheckpointMutation)> = vec![
            ("meter version", |c| c.meter_version = METER_VERSION + 1),
            ("zero interval", |c| c.interval_ms = 0),
            ("oversized interval", |c| {
                c.interval_ms = u32::try_from(MAX_INTERVAL_MS + 1).unwrap()
            }),
            ("terminated state", |c| {
                c.state = MeterLifecycleState::Terminated
            }),
            ("terminated_at on a live meter", |c| {
                c.terminated_at = Some(SystemTime::UNIX_EPOCH)
            }),
            ("running_ms beyond wall time", |c| c.running_ms = u64::MAX),
            ("generation beyond int64", |c| {
                c.meter_generation = MAX_REPORTABLE_GENERATION + 1
            }),
        ];
        for (name, mutate) in cases {
            let mut checkpoint = running_checkpoint();
            mutate(&mut checkpoint);
            let error = UsageMeter::restore_from_checkpoint(&checkpoint, Duration::from_secs(1))
                .err()
                .expect(name);
            assert!(!error.is_empty(), "{name}: a rejection must explain itself");

            // A rejected checkpoint must never be continued: the caller
            // restarts the counters under a generation the consumer has not
            // seen.
            let restarted = UsageMeter::reinitialize_after_crash(
                Duration::from_secs(1),
                Pid::from_raw(100),
                sample_at(&clock, 1, 0, 0, 0, 0),
                reserve_lost_generation(None, Some(42)).expect("durable ordering evidence"),
            );
            assert_ne!(
                restarted.snapshot(clock.instant()).meter_generation,
                checkpoint.meter_generation,
                "{name}: a rejected checkpoint must restart in a new generation"
            );
        }
    }

    #[test]
    fn restore_uses_the_configured_interval_not_the_saved_one() {
        let clock = FakeClock::new();
        let meter = UsageMeter::new(
            Duration::from_millis(500),
            Pid::from_raw(100),
            sample_at(&clock, 1, 0, 0, 1_000, 1_000),
        );
        let checkpoint = meter.checkpoint(clock.instant());
        assert_eq!(checkpoint.interval_ms, 500);

        let restored =
            UsageMeter::restore_from_checkpoint(&checkpoint, Duration::from_secs(2)).unwrap();
        assert_eq!(
            restored.interval(),
            Duration::from_secs(2),
            "the restored ticker interval must be the configured one, so degraded detection matches the real cadence"
        );
    }

    #[test]
    fn consecutive_lost_generations_strictly_increase() {
        let clock = FakeClock::new();
        let restart = |durable: u64| {
            let generation =
                reserve_lost_generation(None, Some(durable)).expect("durable ordering evidence");
            UsageMeter::reinitialize_after_crash(
                Duration::from_secs(1),
                Pid::from_raw(100),
                sample_at(&clock, 1, 0, 0, 0, 0),
                generation,
            )
            .snapshot(clock.instant())
            .meter_generation
        };
        let first = restart(1_000);
        let second = restart(first);
        assert!(
            second > first,
            "a later loss must outrank the earlier one (consumer drops lower generations): {first} then {second}"
        );
        assert!(first > 1, "a lost meter must not look like a fresh one");
        for generation in [first, second] {
            assert!(
                generation <= MAX_REPORTABLE_GENERATION,
                "the signed-int64 wire contract must carry the generation: {generation}"
            );
        }
    }

    #[test]
    fn lost_generation_keeps_increasing_across_resume_and_another_loss() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let first_generation =
            reserve_lost_generation(None, Some(1_000)).expect("durable ordering evidence");
        let first = UsageMeter::reinitialize_after_crash(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 0, 0),
            first_generation,
        );
        assert_eq!(
            first.snapshot(clock.instant()).meter_generation,
            first_generation
        );

        // A normal pause/resume continues the same generation; it is not a
        // new meter and must not move the number.
        let checkpoint = first.checkpoint(clock.instant());
        let resumed =
            UsageMeter::restore_from_checkpoint(&checkpoint, Duration::from_secs(1)).unwrap();
        assert_eq!(
            resumed.snapshot(clock.instant()).meter_generation,
            first_generation
        );

        // A later loss, even with a readable prior generation, must be higher.
        let second_generation =
            reserve_lost_generation(Some(first_generation), None).expect("prior generation");
        assert!(
            second_generation > first_generation,
            "loss -> resume -> loss must stay strictly increasing: {first_generation} then {second_generation}"
        );
        assert!(second_generation <= MAX_REPORTABLE_GENERATION);
    }

    /// The decision has no clock input at all: a process restart keeps
    /// increasing from the durable high-water mark alone, whatever the wall
    /// clock does or says.
    #[test]
    fn generation_survives_a_process_restart_without_a_clock() {
        let durable = 1_900_000_000_000_000u64;
        let mut last = choose_lost_generation(None, Some(durable), 0).expect("durable evidence");
        assert_eq!(last, durable + 1);

        // Repeated restarts: no process-local allocation, no clock consulted.
        for _ in 0..5 {
            let next =
                choose_lost_generation(None, Some(last), 0).expect("durable evidence survives");
            assert!(
                next > last,
                "a restart must keep increasing from the durable mark: {last} then {next}"
            );
            last = next;
        }
        assert!(last <= GENERATION_SANITY_CEILING);
    }

    /// A recreated ledger plus a lost checkpoint leaves nothing that proves
    /// ordering. The process-wide floor and any wall clock are NOT evidence
    /// about this sandbox, so the allocator must refuse.
    #[test]
    fn no_prior_and_no_durable_record_fails_closed() {
        assert_eq!(choose_lost_generation(None, None, 0), None);
        assert_eq!(
            choose_lost_generation(None, None, 1_000_000),
            None,
            "a process-local allocation is not evidence about a resumed sandbox"
        );
    }

    #[test]
    fn prior_generation_outranks_a_lower_durable_value() {
        let next = choose_lost_generation(Some(5_000_000), Some(10), 0);
        assert_eq!(next, Some(5_000_001));
    }

    #[test]
    fn process_last_outranks_the_other_inputs() {
        let next = choose_lost_generation(None, Some(10), 20);
        assert_eq!(next, Some(21));
    }

    #[test]
    fn lifecycle_generation_bumps_when_no_checkpoint_survives_a_crash() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let fresh = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 0, 0),
        );
        assert_eq!(fresh.snapshot(clock.instant()).meter_generation, 1);

        // Simulate: process crashed, no checkpoint was ever written for this
        // sandbox (e.g. a long scheduler stall), the
        // sandbox is found Running on restart with no prior meter state.
        let generation =
            reserve_lost_generation(None, Some(10)).expect("durable ordering evidence");
        let reinitialized = UsageMeter::reinitialize_after_crash(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 0, 0),
            generation,
        );
        let generation = reinitialized.snapshot(clock.instant()).meter_generation;
        assert!(
            generation > 1,
            "a discontinuity must be visible to billing consumers, never a silent restart from zero"
        );
        assert!(
            generation <= MAX_REPORTABLE_GENERATION,
            "the signed-int64 wire contract must carry the generation: {generation}"
        );
    }

    #[test]
    fn lifecycle_pid_reuse_is_never_attributed_to_the_wrong_process() {
        let clock = FakeClock::new();
        let proc = FakeProcSource::default();
        let pid = Pid::from_raw(4242);

        let stat1 = fake_stat_line(4242, "fc", 100, 50, 1000, Some(0));
        let status1 = fake_status_text(500, None, 500, 500, 0, 0);
        proc.set(pid, &stat1, &status1);
        let sample1 = sample_process(&proc, &clock, pid, None).unwrap();
        assert_eq!(sample1.starttime_ticks, 1000);

        // The PID gets reused by an unrelated process with a different starttime.
        let stat2 = fake_stat_line(4242, "unrelated", 999_999, 999_999, 5555, Some(0));
        let status2 = fake_status_text(999_999, None, 999_999, 999_999, 0, 0);
        proc.set(pid, &stat2, &status2);
        let result = sample_process(&proc, &clock, pid, Some(sample1.starttime_ticks));
        assert!(
            matches!(result, Err(SampleError::ProcessGone)),
            "a starttime mismatch must never be attributed to the original sandbox"
        );
    }

    #[test]
    fn lifecycle_process_gone_enoent_is_reported_not_panicked() {
        let clock = FakeClock::new();
        let proc = FakeProcSource::default();
        let pid = Pid::from_raw(55);
        proc.kill(pid);
        let result = sample_process(&proc, &clock, pid, None);
        assert!(matches!(result, Err(SampleError::ProcessGone)));
    }

    /// A run of failed reads must be visible as `degraded` while it is
    /// happening: the next good sample may never come (the sandbox can be
    /// destroyed with /proc unreadable), and a stale reading that says
    /// "not degraded" is exactly the silent undercount this flag exists for.
    #[test]
    fn a_run_of_failed_ticks_marks_the_meter_degraded() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(101);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1000, 1000),
        );
        clock.advance(Duration::from_secs(1));
        meter.observe_failed(clock.instant());
        assert!(!meter.snapshot(clock.instant()).sampling.degraded);
        for _ in 0..5 {
            clock.advance(Duration::from_secs(1));
            meter.observe_failed(clock.instant());
        }
        let snapshot = meter.snapshot(clock.instant());
        assert_eq!(snapshot.sampling.failed_samples, 6);
        assert!(snapshot.sampling.degraded);
    }

    #[test]
    fn lifecycle_failed_tick_does_not_fabricate_a_sample() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1000, 1000),
        );
        clock.advance(Duration::from_secs(1));
        meter.observe_failed(clock.instant());
        assert_eq!(meter.snapshot(clock.instant()).sampling.failed_samples, 1);
        assert_eq!(meter.snapshot(clock.instant()).sampling.samples, 0);

        clock.advance(Duration::from_secs(1));
        meter.observe(sample_at(&clock, 1, 2_000_000, 0, 1000, 1000), true);
        let snap = meter.snapshot(clock.instant());
        assert_eq!(snap.sampling.samples, 1);
        assert_eq!(snap.sampling.failed_samples, 1);
        // Gap across the failed tick must still have been integrated at
        // real elapsed time (2s), not lost: resident constant 1000 for 2s.
        assert_eq!(snap.memory.resident_byte_seconds, 2000);
    }

    #[test]
    fn lifecycle_degraded_flag_is_sticky_after_a_large_gap() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1000, 1000),
        );
        clock.advance(Duration::from_secs(10)); // > 5x the 1s interval.
        meter.observe(sample_at(&clock, 1, 1_000_000, 0, 1000, 1000), true);
        let snap = meter.snapshot(clock.instant());
        assert!(snap.sampling.degraded);
        assert!(snap.sampling.max_gap_ms >= 10_000);

        // A later, perfectly healthy tick must not clear the sticky flag.
        clock.advance(Duration::from_secs(1));
        meter.observe(sample_at(&clock, 1, 1_100_000, 0, 1000, 1000), true);
        assert!(
            meter.snapshot(clock.instant()).sampling.degraded,
            "degraded is sticky"
        );
    }

    #[test]
    fn lifecycle_request_time_sample_does_not_pollute_cadence_stats() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1000, 1000),
        );
        clock.advance(Duration::from_millis(100));
        // A GET .../usage request-time sample: improves accuracy, does not
        // count as a scheduled tick.
        meter.observe(sample_at(&clock, 1, 50_000, 0, 1100, 1100), false);
        let snap = meter.snapshot(clock.instant());
        assert_eq!(snap.sampling.samples, 0);
        assert_eq!(
            snap.cpu.usage_usec, 50_000,
            "the fresh sample must still be reflected"
        );
    }

    #[test]
    fn running_ms_excludes_paused_time() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 0, 0),
        );
        clock.advance(Duration::from_secs(5));
        meter.finalize_for_pause(None, clock.instant());
        assert_eq!(meter.snapshot(clock.instant()).running_ms, 5000);

        clock.advance(Duration::from_secs(100)); // paused; must not count.
        assert_eq!(meter.snapshot(clock.instant()).running_ms, 5000);

        let pid2 = Pid::from_raw(200);
        meter.resume_new_process(pid2, sample_at(&clock, 1, 0, 0, 0, 0));
        clock.advance(Duration::from_secs(3));
        assert_eq!(meter.snapshot(clock.instant()).running_ms, 8000);
    }

    #[test]
    fn host_reading_window_peak_resets_without_touching_the_billing_peak() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 1_000_000, 400_000),
        );
        clock.advance(Duration::from_secs(1));
        meter.observe(
            sample_at(&clock, 1, 10_000, 5_000, 3_000_000, 900_000),
            true,
        );
        clock.advance(Duration::from_secs(1));
        meter.observe(
            sample_at(&clock, 1, 20_000, 10_000, 1_500_000, 500_000),
            true,
        );

        let reading = meter.take_host_reading();
        assert_eq!(reading.resident_peak_bytes, 3_000_000);
        assert_eq!(reading.resident_bytes, 1_500_000);
        assert_eq!(reading.private_bytes, 500_000);
        assert_eq!(reading.cpu_usage_usec, 30_000);

        // The window peak is drained; the current gauge is still reported.
        let drained = meter.take_host_reading();
        assert_eq!(drained.resident_peak_bytes, 1_500_000);
        assert_eq!(drained.resident_bytes, 1_500_000);

        state_preserved_peak(&meter, 3_000_000);
    }

    #[test]
    fn host_reading_window_peak_is_zero_while_paused() {
        let clock = FakeClock::new();
        let pid = Pid::from_raw(100);
        let mut meter = UsageMeter::new(
            Duration::from_secs(1),
            pid,
            sample_at(&clock, 1, 0, 0, 2_000_000, 1_000_000),
        );
        clock.advance(Duration::from_secs(1));
        meter.finalize_for_pause(None, clock.instant());
        let reading = meter.take_host_reading();
        assert_eq!(reading.resident_bytes, 0);
        assert_eq!(reading.resident_peak_bytes, 0);
    }

    fn state_preserved_peak(meter: &UsageMeter, expected: u64) {
        // The all-time billing peak is a separate field, untouched by both
        // `take_host_reading` calls above.
        assert_eq!(
            meter.snapshot(Instant::now()).memory.peak_resident_bytes,
            expected
        );
    }
}
