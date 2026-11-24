//! Per-clone reseal for sandboxes restored from a snapshot.
//!
//! A Firecracker snapshot captures the guest's memory, so every clone of one
//! snapshot starts from the same state: the same CRNG stream, the same
//! `/etc/machine-id`, hostname and boot_id, and the clock the snapshot was
//! taken at. Firecracker documents the guest-side reseal for this case
//! (RNDADDENTROPY followed by RNDRESEEDCRNG) in
//! <https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/random-for-clones.md>;
//! the VMGenID device is the automatic alternative, which needs a guest kernel
//! with ACPI enabled (see `docs/src/deployment/guest-kernel-upgrade.md`).
//!
//! aenv cannot rely on the snapshot's kernel having VMGenID, so it reseals
//! explicitly. The guest side is [`guest/reseal-helper.c`], a static binary
//! built into the server at compile time and uploaded through envd on every
//! restore: no golden image change and no rebake is needed, and an existing
//! snapshot keeps working unchanged.
//!
//! Ordering is a security property, not a convenience: [`init_then_reseal`]
//! executes inside
//! [`FirecrackerSandbox::wait_for_ready`](crate::sandbox::firecracker), and it
//! runs envd's `init` **before** any reseal upload. A restored envd still
//! authenticates with the source sandbox's token until `init` installs this
//! clone's token, so a pre-init upload is rejected with 401 for a tokenized
//! source. The orchestrator keeps the sandbox in `Creating`/`Resuming` (so every
//! guest-facing API rejects it and no proxy route exists) until `wait_for_ready`
//! returns. Any failure therefore fails the sandbox start instead of handing out
//! a clone with shared entropy.

use std::borrow::Cow;
use std::io::Read;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, ensure, Context, Result};
use tracing::{info, warn};

use crate::sandbox::envd::EnvdInstance;
use crate::sandbox::process::{ProcessOpts, ProcessOutput};
use crate::types::SandboxId;

/// Where the uploaded helper lives inside the guest. `/run` is a tmpfs, so the
/// binary never reaches the rootfs upper layer or a later snapshot. Each attempt
/// uses its own suffix so a retry never has to truncate a helper that a killed
/// process still has mapped (`ETXTBSY`).
pub(crate) fn helper_path(attempt: usize) -> String {
    format!("{HELPER_DIR}/reseal-helper.{attempt}")
}

/// Root-only tmpfs directory holding the helper and the per-clone seed.
/// envd creates missing parent directories on upload, so the helper is uploaded
/// first; the directory is then `chmod 0700`ed before the seed is uploaded into
/// it. envd uploads files as 0644, so the directory is what keeps the seed away
/// from other guest users. The helper verifies the directory's ownership, type
/// and mode again before it reads the seed.
pub(crate) const HELPER_DIR: &str = "/run/aenv";

/// Per-clone seed for the guest CRNG, unique per attempt. It is written as a
/// file, never as an argument: argv is visible in `/proc/<pid>/cmdline` and can
/// reach exec logs.
pub(crate) fn seed_path(attempt: usize) -> String {
    format!("{HELPER_DIR}/reseal-seed.{attempt}")
}

/// The guest's own `chmod`. Images without coreutils (distroless, BusyBox-only)
/// have no `/bin/chmod`; every guest has the tools drive bound at `/agentenv`.
pub(crate) const CHMOD_PROGRAM: &str = "/agentenv/bin/busybox";

/// Host entropy credited to the guest CRNG per clone. The helper credits up to
/// 8192 bits, so 64 bytes is credited in full.
pub(crate) const SEED_BYTES: usize = 64;

/// One retry absorbs a transient envd/vsock error while the restored guest is
/// still wiring up its listener. A retry is safe but not a no-op: it uses fresh
/// per-attempt paths, a fresh host seed (so the same entropy bits are never
/// credited twice), re-reads the host clock, and the guest replaces its boot_id
/// mount instead of stacking another one. The identity values stay the same for
/// the clone, so a retry never churns them.
const RESEAL_ATTEMPTS: usize = 2;

/// Upper bound for one guest call inside the deadline. This covers the `chmod`
/// exec and the helper exec (through [`ProcessOpts::timeout`]); uploads have
/// their own `UPLOAD_TIMEOUT`. The helper itself is fast, but a clone restored
/// from a large memory image faults its first pages in slowly: a 5 s bound
/// fired on a healthy guest before the helper had started. The overall
/// deadline still fails a wedged guest; this only stops the first cold call
/// from being mistaken for one. It also sets the per-attempt cap
/// (`3 * CALL_TIMEOUT`).
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether a launch restores a snapshot that needs resealing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResealMode {
    /// A new VM built from a captured snapshot: template/golden start,
    /// snapshot start, or fork child. The guest is a clone and must be resealed.
    Clone,
    /// No reseal: a cold boot whose kernel seeds itself, or a resume of a
    /// paused sandbox, which continues the same VM and its own identity.
    Skip,
}

impl ResealMode {
    /// Reseal is on by default; the config knob exists only for debugging.
    pub(crate) fn required(self, enabled: bool) -> bool {
        enabled && self == ResealMode::Clone
    }
}

/// The reseal identity the guest must apply. Generated per clone from host
/// randomness so two siblings never share a value.
///
/// The plan stores no secret. The `seed` credited to the guest CRNG is drawn
/// per attempt inside [`run`] and never stored here; the fields below are public
/// inside the clone (machine-id is 0444, boot_id is world-readable) and come
/// from a separate draw so no credited byte ever becomes readable there.
pub(crate) struct ResealPlan {
    machine_id: String,
    hostname: String,
    boot_id: String,
}

impl std::fmt::Debug for ResealPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Manual, not derived: if a secret field is ever added to this struct it
        // must not start leaking through a stray `{:?}` in a log line.
        f.debug_struct("ResealPlan")
            .field("machine_id", &self.machine_id)
            .field("hostname", &self.hostname)
            .field("boot_id", &self.boot_id)
            .finish()
    }
}

impl ResealPlan {
    /// Draw a fresh plan for `sandbox_id`.
    pub(crate) fn generate(sandbox_id: &SandboxId) -> Result<Self> {
        // Identity is public in the guest, so it comes from its own draw: 16
        // bytes for the machine id (its canonical 32 hex characters) and a
        // UUIDv4 for boot_id. The credited seed is drawn separately per attempt
        // in `run`, never from these bytes.
        let identity = host_entropy::<32>()?;
        let machine_id = hex(&identity[..16]);

        let mut boot_id_bytes = [0u8; 16];
        boot_id_bytes.copy_from_slice(&identity[16..]);
        self::uuid_v4(&mut boot_id_bytes);
        let boot_id = format!(
            "{}-{}-{}-{}-{}",
            hex(&boot_id_bytes[0..4]),
            hex(&boot_id_bytes[4..6]),
            hex(&boot_id_bytes[6..8]),
            hex(&boot_id_bytes[8..10]),
            hex(&boot_id_bytes[10..16]),
        );

        Ok(Self {
            machine_id,
            hostname: hostname_for(sandbox_id),
            boot_id,
        })
    }

    /// Helper arguments for one attempt. Every value here is public: hex, a
    /// DNS-safe hostname, or a UUID. The seed is not an argument; it goes
    /// through the per-attempt seed file. The clock is passed in because a
    /// retry after a long first attempt must not set a stale time. `attempt`
    /// is recorded in the guest's per-clone attestation, which the pre-flight
    /// uses instead of the snapshot-inherited dmesg line.
    fn helper_args(&self, seed_path: &str, clock_unix_nanos: u128, attempt: usize) -> Vec<String> {
        vec![
            "--seed-file".to_string(),
            seed_path.to_string(),
            "--machine-id".to_string(),
            self.machine_id.clone(),
            "--hostname".to_string(),
            self.hostname.clone(),
            "--boot-id".to_string(),
            self.boot_id.clone(),
            "--clock-ns".to_string(),
            clock_unix_nanos.to_string(),
            "--attempt".to_string(),
            attempt.to_string(),
        ]
    }

    /// The host clock to send for an attempt, read at execution time.
    fn clock_now() -> Result<u128> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("host clock is before the Unix epoch")
            .map(|elapsed| elapsed.as_nanos())
    }
}

/// What a successful reseal cost, for logs and metrics.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResealReport {
    pub attempts: usize,
    pub elapsed: Duration,
}

/// What the readiness handshake cost on one launch, for logs and metrics.
///
/// `init` always runs; the reseal only runs for a launch that restored a
/// snapshot. Both are timed here rather than inferred from the reseal's own
/// `elapsed_ms`, so a slow restore can be attributed from the aenv log alone
/// instead of by joining the Firecracker and ublk-daemon logs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HandshakeReport {
    pub init: Duration,
    pub reseal: Option<ResealReport>,
}

/// The host-to-guest calls the reseal needs. Implemented by envd for real
/// sandboxes and by test doubles for the ordering/failure unit tests.
#[async_trait::async_trait]
pub(crate) trait ResealChannel: Send + Sync {
    /// Upload the helper bytes to `path` in the guest, make the directory
    /// root-only, and make the helper executable. Called before the seed and
    /// before [`run_helper`](Self::run_helper).
    async fn install_helper(&self, path: &str, bytes: &'static [u8]) -> Result<()>;

    /// Write the per-clone seed to `path` inside the root-only directory and
    /// make it unreadable to other users.
    async fn write_seed(&self, path: &str, seed: &[u8]) -> Result<()>;

    /// Run the installed helper as root with `args` and return its output.
    /// The helper consumes and unlinks the seed file itself.
    async fn run_helper(&self, path: &str, args: &[String]) -> Result<ProcessOutput>;
}

#[async_trait::async_trait]
impl ResealChannel for EnvdInstance {
    async fn install_helper(&self, path: &str, bytes: &'static [u8]) -> Result<()> {
        // Upload first: envd creates missing parent directories. The directory
        // is then made root-only, so the brief window in which the 0644 files
        // sit in a 0755 directory is closed before the seed exists.
        self.upload_file(path, Cow::Borrowed(bytes)).await?;
        chmod(self, "0700", &[HELPER_DIR, path]).await
    }

    async fn write_seed(&self, path: &str, seed: &[u8]) -> Result<()> {
        // The seed is the only secret in the protocol. It is uploaded as 0644
        // into the already root-only directory and then tightened to 0600; the
        // helper refuses it if either step failed. `to_vec` is the request body
        // copy reqwest owns; it is freed with the request, while the caller's
        // buffer is zeroized after the attempt (see `run`).
        self.upload_file(path, Cow::Owned(seed.to_vec())).await?;
        chmod(self, "0600", &[path]).await
    }

    async fn run_helper(&self, path: &str, args: &[String]) -> Result<ProcessOutput> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        super::process::Executor::new(self.clone())
            .with_root_user()
            .run_command_with_opts(
                path,
                &args,
                &ProcessOpts::default().with_timeout(CALL_TIMEOUT),
            )
            .await
    }
}

/// `chmod` through the guest's tools drive. Images without coreutils have no
/// `/bin/chmod`, but every guest gets `/agentenv` bound by the tools drive init.
async fn chmod(envd: &EnvdInstance, mode: &str, paths: &[&str]) -> Result<()> {
    let mut args = vec![CHMOD_PROGRAM, "chmod", mode];
    args.extend_from_slice(paths);
    let output = super::process::Executor::new(envd.clone())
        .with_root_user()
        .run_command_with_opts(
            args[0],
            &args[1..],
            &ProcessOpts::default().with_timeout(CALL_TIMEOUT),
        )
        .await
        .with_context(|| format!("chmod {} via {CHMOD_PROGRAM}", paths.join(" ")))?;
    ensure!(
        output.exit_code == 0,
        "chmod {} via {CHMOD_PROGRAM} exited with {}: {}",
        paths.join(" "),
        output.exit_code,
        output.stderr.trim()
    );
    Ok(())
}

/// The ordered readiness handshake for a restored sandbox.
///
/// `init` must run first: a restored envd still authenticates with the SOURCE
/// sandbox's access token until `init` installs this clone's token, so any
/// upload before it is rejected with 401 for a tokenized source (secure v2
/// sandboxes, their snapshots and their forks). This function is the single
/// place that order lives and `FirecrackerSandbox::wait_for_ready` calls it.
pub(crate) async fn init_then_reseal(
    channel: &dyn ResealChannel,
    init: impl std::future::Future<Output = Result<()>>,
    reseal: Option<(&ResealPlan, Duration)>,
) -> Result<HandshakeReport> {
    let init_started = Instant::now();
    crate::operation::staged("init_guest", async { init.await.context("envd init") }).await?;
    let init = init_started.elapsed();
    let reseal = match reseal {
        Some((plan, deadline)) => {
            Some(crate::operation::staged("reseal", run(channel, plan, deadline)).await?)
        }
        None => None,
    };
    Ok(HandshakeReport { init, reseal })
}

/// Reseal the guest behind `channel`, retrying once, and fail closed.
///
/// The whole reseal is bounded by `deadline`: launch holds the drive-owner
/// reconcile lock across readiness, so a wedged envd call must never hang it.
/// Returns what the attempt cost. Any error means the clone must not be used.
///
/// Every attempt credits a fresh 64-byte host seed. The bytes reach the guest
/// only as a root-only tmpfs file and the host copy is zeroized when the attempt
/// ends; the retry never re-credits entropy the guest already consumed.
pub(crate) async fn run(
    channel: &dyn ResealChannel,
    plan: &ResealPlan,
    deadline: Duration,
) -> Result<ResealReport> {
    let helper = helper_binary()?;
    let started = Instant::now();
    let mut last_error = None;

    for attempt in 1..=RESEAL_ATTEMPTS {
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            last_error = Some(anyhow!("clone reseal deadline of {deadline:?} exceeded"));
            break;
        }
        let helper_path = helper_path(attempt);
        let seed_path = seed_path(attempt);
        let seed = match host_entropy::<SEED_BYTES>() {
            Ok(seed) => zeroize::Zeroizing::new(seed),
            Err(error) => {
                last_error = Some(error);
                break;
            }
        };
        let attempt_result = match tokio::time::timeout(
            remaining.min(CALL_TIMEOUT * 3),
            attempt_once(
                channel,
                &helper_path,
                &seed_path,
                helper,
                &seed[..],
                plan,
                attempt,
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow!("clone reseal attempt timed out")),
        };

        match attempt_result {
            Ok(()) => {
                let elapsed = started.elapsed();
                record_metrics("ok", elapsed);
                info!(
                    machine_id = %plan.machine_id,
                    hostname = %plan.hostname,
                    boot_id = %plan.boot_id,
                    attempts = attempt,
                    elapsed_ms = elapsed.as_millis() as u64,
                    "clone reseal completed"
                );
                return Ok(ResealReport {
                    attempts: attempt,
                    elapsed,
                });
            }
            Err(error) => {
                warn!(
                    attempt,
                    attempts = RESEAL_ATTEMPTS,
                    error = %format_args!("{error:#}"),
                    "clone reseal attempt failed"
                );
                last_error = Some(error);
            }
        }
    }

    let elapsed = started.elapsed();
    record_metrics("error", elapsed);
    Err(last_error.expect("at least one reseal attempt runs"))
}

async fn attempt_once(
    channel: &dyn ResealChannel,
    helper_path: &str,
    seed_path: &str,
    helper: &'static [u8],
    seed: &[u8],
    plan: &ResealPlan,
    attempt: usize,
) -> Result<()> {
    channel
        .install_helper(helper_path, helper)
        .await
        .context("install reseal helper")?;
    channel
        .write_seed(seed_path, seed)
        .await
        .context("write reseal seed")?;
    // Read the host clock *after* the uploads, immediately before the helper
    // runs. Sampling it earlier leaves every clone behind by the upload time.
    let args = plan.helper_args(seed_path, ResealPlan::clock_now()?, attempt);
    let output = channel
        .run_helper(helper_path, &args)
        .await
        .context("run reseal helper")?;
    if output.exit_code != 0 {
        bail!(
            "reseal helper exited with {} (stdout: {}, stderr: {})",
            output.exit_code,
            output.stdout.trim(),
            output.stderr.trim()
        );
    }
    Ok(())
}

fn record_metrics(status: &'static str, elapsed: Duration) {
    metrics::histogram!(
        "agentenv_sandbox_clone_reseal_duration_seconds",
        "status" => status,
    )
    .record(elapsed.as_secs_f64());
}

/// The helper compiled by `build.rs`. Empty when the server was built on a
/// non-Linux host, where no guest can be started; [`helper_binary`] turns that
/// into a startup failure instead of a silently unresealed clone.
const HELPER_BINARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/aenv-reseal-helper"));

fn helper_binary() -> Result<&'static [u8]> {
    if HELPER_BINARY.is_empty() {
        bail!(
            "the clone reseal helper is not built into this binary; \
             build on Linux with a C compiler available (guest/reseal-helper.c)"
        );
    }
    Ok(HELPER_BINARY)
}

/// Host entropy for one clone. A short read from an initialized host CRNG does
/// not block; this is not on a hot path today but it is on the resume path, so
/// it stays a plain read instead of a thread hop.
///
/// Every caller gets its own draw: the credited seed and the public identity
/// never come from the same bytes.
fn host_entropy<const N: usize>() -> Result<[u8; N]> {
    let mut entropy = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut entropy))
        .context("read host entropy from /dev/urandom")?;
    Ok(entropy)
}

/// Per-sandbox hostname.
///
/// `aenv` does not set one today (the golden keeps the image's `localhost`), so
/// each sandbox gets `aenv-<16 hex>` for in-guest readability. The 16 hex
/// characters are the *tail* of the UUID, not the prefix: a v7 UUID starts with
/// a 48-bit millisecond timestamp, so a fork burst in one millisecond would
/// collide on the prefix. The last 64 bits hold the variant bits plus the
/// 62-bit random tail, so names are distinct with overwhelming probability.
/// This is a readability identifier, not a security boundary (the machine-id,
/// boot_id and CRNG are what must not be shared).
fn hostname_for(sandbox_id: &SandboxId) -> String {
    let id = sandbox_id.to_string().replace('-', "");
    format!("aenv-{}", &id[id.len().saturating_sub(16)..])
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Turn 16 random bytes into an RFC 4122 version 4 UUID (the version and
/// variant nibbles carry no entropy).
fn uuid_v4(bytes: &mut [u8; 16]) {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeChannel {
        installed: Mutex<Vec<(String, usize)>>,
        seeds: Mutex<Vec<Vec<u8>>>,
        runs: Mutex<Vec<Vec<String>>>,
        install_failures: Mutex<usize>,
        seed_failures: Mutex<usize>,
        run_failures: Mutex<usize>,
        run_exit_code: Mutex<i32>,
    }

    impl FakeChannel {
        fn calls(&self) -> Vec<String> {
            let mut calls = Vec::new();
            let installed = self.installed.lock().unwrap();
            if !installed.is_empty() {
                calls.push(format!("install:{}:{}", installed[0].0, installed[0].1));
            }
            for seed in self.seeds.lock().unwrap().iter() {
                calls.push(format!("seed:{}", seed.len()));
            }
            for run in self.runs.lock().unwrap().iter() {
                calls.push(format!("run:{}", run[0]));
            }
            calls
        }

        fn run_count(&self) -> usize {
            self.runs.lock().unwrap().len()
        }

        fn seed_writes(&self) -> usize {
            self.seeds.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl ResealChannel for FakeChannel {
        async fn install_helper(&self, path: &str, bytes: &'static [u8]) -> Result<()> {
            let mut failures = self.install_failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                bail!("simulated upload failure");
            }
            self.installed
                .lock()
                .unwrap()
                .push((path.to_string(), bytes.len()));
            Ok(())
        }

        async fn write_seed(&self, _path: &str, seed: &[u8]) -> Result<()> {
            let mut failures = self.seed_failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                bail!("simulated seed write failure");
            }
            self.seeds.lock().unwrap().push(seed.to_vec());
            Ok(())
        }

        async fn run_helper(&self, path: &str, args: &[String]) -> Result<ProcessOutput> {
            assert!(path.starts_with(HELPER_DIR));
            self.runs.lock().unwrap().push(args.to_vec());
            let mut failures = self.run_failures.lock().unwrap();
            let exit_code = if *failures > 0 {
                *failures -= 1;
                1
            } else {
                *self.run_exit_code.lock().unwrap()
            };
            Ok(ProcessOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code,
            })
        }
    }

    const TEST_DEADLINE: Duration = Duration::from_secs(5);

    /// A channel that never answers, to prove the deadline fails closed.
    struct HangingChannel;

    #[async_trait::async_trait]
    impl ResealChannel for HangingChannel {
        async fn install_helper(&self, _path: &str, _bytes: &'static [u8]) -> Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }
        async fn write_seed(&self, _path: &str, _seed: &[u8]) -> Result<()> {
            Ok(())
        }
        async fn run_helper(&self, _path: &str, _args: &[String]) -> Result<ProcessOutput> {
            Ok(ProcessOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 0,
            })
        }
    }

    fn plan() -> ResealPlan {
        ResealPlan {
            machine_id: "0123456789abcdef0123456789abcdef".to_string(),
            hostname: "aenv-0123456789abcdef".to_string(),
            boot_id: "01234567-89ab-4cde-8f01-23456789abcd".to_string(),
        }
    }

    #[test]
    fn reseal_runs_for_clones_only_and_can_be_disabled() {
        assert!(ResealMode::Clone.required(true));
        assert!(!ResealMode::Clone.required(false));
        assert!(!ResealMode::Skip.required(true));
        assert!(!ResealMode::Skip.required(false));
    }

    #[tokio::test]
    async fn installs_writes_the_seed_then_runs_and_keeps_the_seed_out_of_argv() {
        let channel = FakeChannel::default();
        let plan = plan();
        let report = run(&channel, &plan, TEST_DEADLINE).await.unwrap();

        let calls = channel.calls();
        assert_eq!(
            calls.len(),
            3,
            "install, seed write and run in order: {calls:?}"
        );
        assert!(
            calls[0].starts_with("install:/run/aenv/reseal-helper.1:"),
            "{calls:?}"
        );
        assert_eq!(calls[1], "seed:64");
        assert_eq!(calls[2], "run:--seed-file");

        let seeds = channel.seeds.lock().unwrap().clone();
        assert_eq!(
            seeds[0].len(),
            SEED_BYTES,
            "the credited seed travels as a file"
        );

        let args = channel.runs.lock().unwrap()[0].clone();
        let before_call = ResealPlan::clock_now().unwrap();
        let pairs: HashMap<&str, &str> = args
            .chunks(2)
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        assert_eq!(pairs["--seed-file"], "/run/aenv/reseal-seed.1");
        assert_eq!(pairs["--machine-id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(pairs["--hostname"], "aenv-0123456789abcdef");
        assert_eq!(pairs["--boot-id"], "01234567-89ab-4cde-8f01-23456789abcd");
        // The clock is read at execution time, not taken from the plan.
        let clock: u128 = pairs["--clock-ns"].parse().unwrap();
        assert!(clock > 1_700_000_000_000_000_000);
        assert!(clock <= before_call, "attempt clock is host-now");
        assert_eq!(
            pairs["--attempt"], "1",
            "the attestation records the attempt"
        );
        assert!(
            !args.iter().any(|arg| arg.contains(&hex(&seeds[0]))),
            "the seed is never visible in the helper's command line"
        );
        assert_eq!(report.attempts, 1);
    }

    #[tokio::test]
    async fn init_runs_before_any_reseal_upload() {
        // The fake channel records whether init had already happened when the
        // first guest call arrived; this is the order that makes the reseal
        // work against a tokenized source.
        struct OrderingChannel {
            init_done: std::sync::Arc<std::sync::atomic::AtomicBool>,
            seen: Mutex<Vec<&'static str>>,
        }

        #[async_trait::async_trait]
        impl ResealChannel for OrderingChannel {
            async fn install_helper(&self, _path: &str, _bytes: &'static [u8]) -> Result<()> {
                self.seen.lock().unwrap().push("install");
                assert!(
                    self.init_done.load(std::sync::atomic::Ordering::SeqCst),
                    "the helper was uploaded before envd init"
                );
                Ok(())
            }
            async fn write_seed(&self, _path: &str, _seed: &[u8]) -> Result<()> {
                Ok(())
            }
            async fn run_helper(&self, _path: &str, _args: &[String]) -> Result<ProcessOutput> {
                Ok(ProcessOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                })
            }
        }

        let init_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let channel = OrderingChannel {
            init_done: init_done.clone(),
            seen: Mutex::new(Vec::new()),
        };
        let plan = plan();
        let init = {
            let init_done = init_done.clone();
            async move {
                init_done.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        };

        let report = init_then_reseal(&channel, init, Some((&plan, TEST_DEADLINE)))
            .await
            .unwrap();

        assert_eq!(*channel.seen.lock().unwrap(), vec!["install"]);
        let reseal = report.reseal.expect("a clone launch reports its reseal");
        assert_eq!(reseal.attempts, 1);
    }

    #[tokio::test]
    async fn a_failed_init_skips_the_reseal() {
        let channel = FakeChannel::default();
        let error = init_then_reseal(
            &channel,
            async { Err(anyhow!("init exploded")) },
            Some((&plan(), TEST_DEADLINE)),
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains("init exploded"));
        assert_eq!(channel.calls().len(), 0, "nothing touched the guest");
    }

    #[tokio::test]
    async fn no_plan_means_init_only() {
        let channel = FakeChannel::default();
        let report = init_then_reseal(&channel, async { Ok(()) }, None)
            .await
            .unwrap();
        assert!(channel.calls().is_empty());
        assert!(report.reseal.is_none(), "no plan means no reseal ran");
        assert!(report.init < Duration::from_secs(1), "init is timed");
    }

    #[tokio::test]
    async fn the_handshake_report_times_init_separately_from_the_reseal() {
        // A cold restore spends most of its budget before the reseal even
        // starts, so `init` is timed on its own: the reseal's own
        // `elapsed_ms` cannot attribute a slow launch.
        let channel = FakeChannel::default();
        let report = init_then_reseal(
            &channel,
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(())
            },
            None,
        )
        .await
        .unwrap();

        assert!(
            report.init >= Duration::from_millis(40),
            "init's own cost is reported: {:?}",
            report.init
        );
        assert!(channel.calls().is_empty());
    }

    #[tokio::test]
    async fn a_hung_guest_call_fails_closed_at_the_deadline() {
        let started = Instant::now();
        let error = run(&HangingChannel, &plan(), Duration::from_millis(80))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("timed out") || message.contains("deadline"),
            "the deadline error is reported: {message}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn the_chmod_program_is_the_tools_drive_busybox() {
        // Distroless and BusyBox-only images have no /bin/chmod; every guest
        // has the tools drive bound at /agentenv.
        assert_eq!(CHMOD_PROGRAM, "/agentenv/bin/busybox");
        assert!(!CHMOD_PROGRAM.starts_with("/bin/"));
    }

    #[tokio::test]
    async fn retries_once_then_succeeds() {
        let channel = FakeChannel::default();
        *channel.install_failures.lock().unwrap() = 1;

        let report = run(&channel, &plan(), TEST_DEADLINE).await.unwrap();

        assert_eq!(report.attempts, 2);
        assert_eq!(channel.run_count(), 1, "the failed attempt never ran");
        assert_eq!(channel.seed_writes(), 1, "the failed attempt wrote no seed");
    }

    #[tokio::test]
    async fn a_failed_seed_write_fails_closed_and_is_retried() {
        let channel = FakeChannel::default();
        *channel.seed_failures.lock().unwrap() = RESEAL_ATTEMPTS;

        let error = run(&channel, &plan(), TEST_DEADLINE).await.unwrap_err();

        assert!(
            format!("{error:#}").contains("simulated seed write failure"),
            "the last attempt's cause is reported: {error:#}"
        );
        assert_eq!(
            channel.run_count(),
            0,
            "the helper never ran without a seed"
        );
    }

    #[tokio::test]
    async fn fails_closed_after_the_last_attempt() {
        let channel = FakeChannel::default();
        *channel.install_failures.lock().unwrap() = RESEAL_ATTEMPTS;

        let error = run(&channel, &plan(), TEST_DEADLINE).await.unwrap_err();

        assert!(
            format!("{error:#}").contains("simulated upload failure"),
            "the last attempt's cause is reported: {error:#}"
        );
        assert_eq!(channel.run_count(), 0);
        assert_eq!(channel.seed_writes(), 0);
    }

    #[tokio::test]
    async fn a_nonzero_helper_exit_is_an_error_and_is_retried_with_a_fresh_seed() {
        let channel = FakeChannel::default();
        *channel.run_failures.lock().unwrap() = 1;

        let report = run(&channel, &plan(), TEST_DEADLINE).await.unwrap();

        assert_eq!(report.attempts, 2);
        assert_eq!(channel.run_count(), 2, "the helper is retried");
        let seeds = channel.seeds.lock().unwrap().clone();
        assert_eq!(seeds.len(), 2, "each attempt writes its own seed");
        assert_eq!(seeds[0].len(), SEED_BYTES);
        assert_eq!(seeds[1].len(), SEED_BYTES);
        assert_ne!(
            seeds[0], seeds[1],
            "the retry must not re-credit the same entropy"
        );
        let runs = channel.runs.lock().unwrap().clone();
        assert_eq!(runs[0][1], "/run/aenv/reseal-seed.1");
        assert_eq!(runs[1][1], "/run/aenv/reseal-seed.2");
        assert!(
            runs[0]
                .windows(2)
                .any(|pair| pair[0] == "--attempt" && pair[1] == "1"),
            "first attempt is numbered: {:?}",
            runs[0]
        );
        assert!(
            runs[1]
                .windows(2)
                .any(|pair| pair[0] == "--attempt" && pair[1] == "2"),
            "retry is numbered: {:?}",
            runs[1]
        );
    }

    #[tokio::test]
    async fn a_helper_that_always_fails_stops_after_the_last_attempt() {
        let channel = FakeChannel::default();
        *channel.run_exit_code.lock().unwrap() = 1;

        let error = run(&channel, &plan(), TEST_DEADLINE).await.unwrap_err();

        assert!(error.to_string().contains("exited with 1"));
        assert_eq!(
            channel.run_count(),
            RESEAL_ATTEMPTS,
            "a guest-side failure is retried once, then fails closed"
        );
    }

    #[test]
    fn hostname_is_stable_per_sandbox_and_dns_safe() {
        // 01a1a7eb-872a-74e0-b9dd-d06ab95729a8: the name comes from the tail.
        let id = SandboxId::parse_str("01a1a7eb-872a-74e0-b9dd-d06ab95729a8").unwrap();
        let hostname = hostname_for(&id);
        assert_eq!(hostname, "aenv-b9ddd06ab95729a8");
        assert_eq!(hostname, hostname_for(&id));
        assert!(hostname.len() <= 63);
        assert!(hostname
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn hostnames_from_a_burst_of_sandbox_ids_never_collide() {
        // Uuid::now_v7 starts with a 48-bit millisecond timestamp, so a tight
        // loop produces many ids in the same millisecond. The hostname must
        // still be unique, which the timestamp prefix would not give.
        let hostnames: Vec<String> = (0..10_000)
            .map(|_| hostname_for(&SandboxId::new()))
            .collect();
        let unique: std::collections::HashSet<&String> = hostnames.iter().collect();
        assert_eq!(unique.len(), hostnames.len(), "hostname collision");
        for hostname in &hostnames {
            assert!(hostname.starts_with("aenv-"));
            assert!(hostname.len() <= 63);
            assert!(hostname
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        }
    }

    #[tokio::test]
    async fn identity_never_derives_from_the_credited_seed() {
        // machine-id and boot_id are world-readable in the guest, so no
        // credited byte may reach them. The plan's identity draw and each
        // attempt's seed draw are independent.
        for _ in 0..16 {
            let channel = FakeChannel::default();
            let plan = ResealPlan::generate(&SandboxId::new()).unwrap();
            run(&channel, &plan, TEST_DEADLINE).await.unwrap();
            let seed_hex = hex(&channel.seeds.lock().unwrap()[0]);
            let boot_id_hex = plan.boot_id.replace('-', "");
            assert_eq!(plan.machine_id.len(), 32);
            assert_eq!(plan.boot_id.len(), 36);
            assert!(
                !seed_hex.contains(&plan.machine_id),
                "the machine-id appears in the credited seed"
            );
            assert!(
                !seed_hex.contains(&boot_id_hex),
                "the boot-id appears in the credited seed"
            );
            for window in seed_hex.as_bytes().chunks(16).take(4) {
                let window = std::str::from_utf8(window).unwrap();
                assert!(!plan.machine_id.contains(window));
                assert!(!boot_id_hex.contains(window));
            }
        }
    }

    #[test]
    fn logs_never_contain_the_credited_seed() {
        use std::sync::Arc;

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let channel = FakeChannel::default();
        let plan = plan();

        // A scoped subscriber on a current-thread runtime: a global one would
        // race with any other component that installs a global subscriber,
        // and events would silently bypass the capture.
        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build current-thread test runtime");
            runtime.block_on(async {
                run(&channel, &plan, TEST_DEADLINE).await.unwrap();
                // The failure path logs the helper's cause too.
                *channel.run_exit_code.lock().unwrap() = 1;
                let _ = run(&channel, &plan, TEST_DEADLINE).await;
            });
        });

        let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(!logs.is_empty(), "the reseal logs progress");
        let credited = channel.seeds.lock().unwrap().clone();
        assert!(!credited.is_empty(), "attempts wrote seeds");
        for seed in &credited {
            let seed = hex(seed);
            assert!(!logs.contains(&seed), "the credited seed is never logged");
            for window in seed.as_bytes().chunks(16).take(4) {
                let window = std::str::from_utf8(window).unwrap();
                assert!(
                    !logs.contains(window),
                    "no part of the credited seed is logged: {window}"
                );
            }
        }
    }

    #[tokio::test]
    async fn two_plans_never_share_identity_and_each_run_credits_new_entropy() {
        let id = SandboxId::new();
        let first = ResealPlan::generate(&id).unwrap();
        let second = ResealPlan::generate(&id).unwrap();
        assert_ne!(first.machine_id, second.machine_id);
        assert_ne!(first.boot_id, second.boot_id);
        assert_eq!(first.hostname, second.hostname, "same sandbox, same name");

        let first_channel = FakeChannel::default();
        let second_channel = FakeChannel::default();
        run(&first_channel, &first, TEST_DEADLINE).await.unwrap();
        run(&second_channel, &second, TEST_DEADLINE).await.unwrap();
        assert_ne!(
            first_channel.seeds.lock().unwrap()[0],
            second_channel.seeds.lock().unwrap()[0],
            "two clones never share the credited seed"
        );
    }

    #[test]
    fn the_clock_is_read_from_the_host_at_attempt_time() {
        // A plan carries no clock, so a retry cannot reuse a stale time.
        let now = ResealPlan::clock_now().unwrap();
        assert!(now > 1_700_000_000_000_000_000);
        let later = ResealPlan::clock_now().unwrap();
        assert!(later >= now);
    }

    #[test]
    fn boot_id_is_a_v4_uuid() {
        let mut bytes = [0u8; 16];
        uuid_v4(&mut bytes);
        assert_eq!(bytes[6] >> 4, 4, "version nibble");
        assert_eq!(bytes[8] >> 6, 0b10, "variant bits");
    }
}
