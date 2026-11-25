//! Sandbox-scoped broker handle.
//!
//! A [`VsockEndpoint`] owns everything the host runs for one sandbox's vsock
//! device: one listener per registered guest-to-host service and the admission
//! state for host-to-guest connections. Tasks and sockets live exactly as long
//! as the endpoint: [`VsockEndpoint::shutdown`] (or dropping the last clone)
//! aborts every task and unlinks the sockets.
//!
//! Firecracker multiplexes all connections of a device on one VMM thread and
//! dials host listeners with a blocking `connect`, so a listener that stops
//! accepting can stall the whole VM. Accept loops therefore never wait on
//! anything but `accept`: excess connections are closed immediately and the
//! caps are enforced here, host side, because a hostile guest bypasses the
//! in-guest relay.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

use super::registry::{GuestConnection, ServicePort, VsockService, VsockServices, SHELL_PORT};
use super::uds;
use crate::cfg::{ConfigManager, VsockConfig};
use crate::types::SandboxId;

/// File name of Firecracker's host-side vsock socket inside the work dir.
///
/// The path is relative on purpose: Firecracker runs with the sandbox work dir
/// as its working directory, stores the literal string in snapshots and
/// re-binds it relative to the restored process's directory, so every restored
/// or forked child gets its own socket.
pub const UDS_FILE_NAME: &str = "vsock.sock";

/// Accept errors that clear on their own (fd or buffer exhaustion).
const ACCEPT_BACKOFF: Duration = Duration::from_millis(10);
/// The relay/listener backlog is eight, and Linux accepts one connection beyond
/// the configured backlog (`queue_len > sk_max_ack_backlog`), so reserve nine
/// table entries per registered guest-to-host service. Accepted plus queued
/// connections then stay within the configured sandbox guest cap.
const SERVICE_BACKLOG_RESERVE: usize = 9;

/// Firecracker keeps a connection whose host side closed in its table for up to
/// `CONN_SHUTDOWN_TIMEOUT_MS` (2000 ms) even if the guest never closes its end.
/// Accounting and refusal windows are padded beyond that.
const TABLE_LINGER: Duration = Duration::from_millis(2500);

/// Minimum time a saturated service stays unbound (see [`AcceptLoop`]).
const REFUSE_COOLDOWN: Duration = Duration::from_millis(2500);

/// A refused service reopens once usage is at or below this percentage of
/// every cap, so it cannot flap at the boundary.
const REOPEN_PERCENT: usize = 80;

static NEXT_ENDPOINT_ID: AtomicU64 = AtomicU64::new(1);

static NODE_GUEST_PERMITS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| {
    Arc::new(Semaphore::new(
        ConfigManager::global_config()
            .vsock
            .max_node_guest_connections,
    ))
});

/// Descriptors one admitted guest connection holds: the accepted stream plus
/// the handler's upstream (for example a TCP or UNIX connection).
const FDS_PER_GUEST_CONNECTION: u32 = 2;

/// Process-wide descriptor budget for guest-initiated connections.
///
/// Per-sandbox caps alone do not protect the server: many sandboxes, or one
/// hostile guest per sandbox, can multiply them past `RLIMIT_NOFILE` and starve
/// the API and every other sandbox. The budget is a fraction of the soft limit
/// minus a reserve for everything else; admission sheds by closing when it is
/// exhausted. Host-initiated connections are bounded per sandbox and covered by
/// the reserve, so they keep working while guests flood.
#[derive(Clone, Debug)]
pub struct FdBudget {
    permits: Arc<Semaphore>,
    total: usize,
}

impl FdBudget {
    /// A budget of exactly `units` descriptors.
    pub fn new(units: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(units)),
            total: units,
        }
    }

    /// `percent` of the soft `RLIMIT_NOFILE` value, minus `reserve`.
    pub fn from_nofile_limit(soft_limit: u64, percent: usize, reserve: usize) -> Self {
        let soft = usize::try_from(soft_limit.min(1 << 24)).unwrap_or(1 << 24);
        Self::new((soft * percent.min(100) / 100).saturating_sub(reserve))
    }

    /// Budget derived from this process's current soft descriptor limit.
    pub fn for_process(config: &VsockConfig) -> Self {
        let soft = nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
            .map(|(soft, _)| soft)
            .unwrap_or(1024);
        let budget = Self::from_nofile_limit(
            soft,
            config.process_fd_budget_percent,
            config.process_fd_reserve,
        );
        metrics::gauge!("agentenv_vsock_fd_budget_total").set(budget.total as f64);
        info!(
            rlimit_nofile = soft,
            budget = budget.total,
            "vsock process descriptor budget"
        );
        budget
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    fn try_take(&self) -> Option<FdPermit> {
        let permit = Arc::clone(&self.permits)
            .try_acquire_many_owned(FDS_PER_GUEST_CONNECTION)
            .ok()?;
        metrics::gauge!("agentenv_vsock_fd_budget_in_use")
            .increment(f64::from(FDS_PER_GUEST_CONNECTION));
        Some(FdPermit { _permit: permit })
    }
}

/// Held by an admitted guest connection; returns its descriptors on drop.
pub(super) struct FdPermit {
    _permit: OwnedSemaphorePermit,
}

impl Drop for FdPermit {
    fn drop(&mut self) {
        metrics::gauge!("agentenv_vsock_fd_budget_in_use")
            .decrement(f64::from(FDS_PER_GUEST_CONNECTION));
    }
}

/// Everything an admitted guest connection holds; dropping releases it.
///
/// The per-sandbox permit models a slot of Firecracker's 1023-entry connection
/// table, which keeps closed connections for [`TABLE_LINGER`]: it is returned
/// only that long after the connection ends, so a guest that opens and closes
/// connections quickly (or never closes shed ones) cannot push the table past
/// the sandbox cap and starve host-initiated connects.
pub(super) struct AdmissionPermits {
    _service: OwnedSemaphorePermit,
    sandbox: Option<OwnedSemaphorePermit>,
    _node: OwnedSemaphorePermit,
    _fds: FdPermit,
    linger: Duration,
    counters: Arc<Counters>,
}

impl Drop for AdmissionPermits {
    fn drop(&mut self) {
        let Some(permit) = self.sandbox.take() else {
            return;
        };
        if self.linger.is_zero() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (linger, counters) = (self.linger, Arc::clone(&self.counters));
        counters.guest_lingering.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            tokio::time::sleep(linger).await;
            drop(permit);
            counters.guest_lingering.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

static PROCESS_FD_BUDGET: LazyLock<FdBudget> =
    LazyLock::new(|| FdBudget::for_process(&ConfigManager::global_config().vsock));

/// Connection caps and timeouts applied to one endpoint.
#[derive(Clone, Debug)]
pub struct VsockLimits {
    pub max_guest_connections: usize,
    pub max_connections_per_service: usize,
    pub max_host_connections: usize,
    pub idle_timeout: Duration,
    /// Guest-to-host idle budgets in ServicePort::ALL order (git, cache,
    /// host-services). EnvD and shell are host-initiated and have no transport
    /// idle cutoff.
    pub service_idle_timeouts: [Duration; 3],
    /// Hard upper bound on a guest-initiated connection, even when it appears
    /// half-closed because Firecracker does not preserve AF_VSOCK half-close.
    pub max_connection_lifetime: Duration,
    pub connect_timeout: Duration,
    /// Node-wide cap size, used for reopen headroom.
    node_guest_total: usize,
    /// Minimum time a saturated service stays unbound.
    pub refuse_cooldown: Duration,
    /// How long a closed guest connection keeps occupying a sandbox slot.
    pub table_linger: Duration,
    fd_budget: FdBudget,
    node_guest_permits: Arc<Semaphore>,
}

impl VsockLimits {
    /// Limits from the process config; the node-wide cap is shared by every
    /// endpoint created this way.
    pub fn from_config(config: &VsockConfig) -> Self {
        Self {
            max_guest_connections: config.max_guest_connections,
            max_host_connections: config.max_host_connections,
            max_connections_per_service: config.max_connections_per_service,
            idle_timeout: Duration::ZERO,
            service_idle_timeouts: [
                Duration::from_secs(config.git_idle_timeout_secs),
                Duration::from_secs(config.cache_idle_timeout_secs),
                Duration::from_secs(config.host_services_idle_timeout_secs),
            ],
            max_connection_lifetime: Duration::from_secs(config.max_connection_lifetime_secs),
            connect_timeout: Duration::from_millis(config.connect_timeout_ms),
            node_guest_permits: Arc::clone(&NODE_GUEST_PERMITS),
            fd_budget: PROCESS_FD_BUDGET.clone(),
            node_guest_total: config.max_node_guest_connections,
            refuse_cooldown: REFUSE_COOLDOWN,
            table_linger: TABLE_LINGER,
        }
    }

    /// Limits with a private node-wide cap, for tests and embedders that do not
    /// share the process-wide budget.
    pub fn with_node_cap(mut self, max_node_guest_connections: usize) -> Self {
        self.node_guest_permits = Arc::new(Semaphore::new(max_node_guest_connections));
        self.node_guest_total = max_node_guest_connections;
        self
    }

    /// Replaces the process-wide descriptor budget, for tests and embedders.
    pub fn with_fd_budget(mut self, budget: FdBudget) -> Self {
        self.fd_budget = budget;
        self
    }

    fn idle_timeout_for(&self, port: ServicePort) -> Duration {
        match port {
            ServicePort::GitMirror => self.service_idle_timeouts[0],
            ServicePort::CacheProxy => self.service_idle_timeouts[1],
            ServicePort::HostServices => self.service_idle_timeouts[2],
        }
    }
}

/// Host-initiated destinations. The guest ports are fixed by the relay
/// contract; callers cannot name a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostService {
    /// envd in the guest (`[tools].control_plane_port`).
    Envd,
    /// Shell/SSH relay to the guest's loopback sshd.
    Shell,
}

impl HostService {
    const fn name(self) -> &'static str {
        match self {
            HostService::Envd => "envd",
            HostService::Shell => "shell",
        }
    }
}

/// Last-activity clock shared between a connection and the idle sweeper.
#[derive(Debug)]
pub(super) struct Activity {
    epoch: Instant,
    last_ms: AtomicU64,
}

impl Activity {
    fn new() -> Arc<Self> {
        let epoch = Instant::now();
        Arc::new(Self {
            epoch,
            last_ms: AtomicU64::new(epoch.elapsed().as_millis() as u64),
        })
    }

    pub(super) fn touch(&self) {
        self.last_ms
            .store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        let now = self.epoch.elapsed().as_millis() as u64;
        Duration::from_millis(now.saturating_sub(self.last_ms.load(Ordering::Relaxed)))
    }
}

/// Keeps the node-wide active-connection gauge accurate.
pub(super) struct ActiveGuard {
    direction: &'static str,
    service: &'static str,
}

impl ActiveGuard {
    pub(super) fn new(direction: &'static str, service: &'static str) -> Self {
        metrics::gauge!("agentenv_vsock_active_connections", "direction" => direction, "service" => service)
            .increment(1.0);
        Self { direction, service }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        metrics::gauge!("agentenv_vsock_active_connections", "direction" => self.direction, "service" => self.service)
            .decrement(1.0);
    }
}

/// Per-endpoint counters, readable without a metrics recorder.
#[derive(Debug, Default)]
struct Counters {
    guest_accepted: AtomicU64,
    guest_shed_service_cap: AtomicU64,
    guest_shed_sandbox_cap: AtomicU64,
    guest_shed_node_cap: AtomicU64,
    guest_shed_fd_budget: AtomicU64,
    guest_idle_closed: AtomicU64,
    guest_lifetime_closed: AtomicU64,
    breaker_trips: AtomicU64,
    breaker_reopens: AtomicU64,
    breaker_refusing: AtomicU64,
    guest_lingering: AtomicU64,
    guest_accept_errors: AtomicU64,
    host_connected: AtomicU64,
    host_failed: AtomicU64,
    host_shed: AtomicU64,
}

/// Balances the refusing gauge even when the accept task is aborted while it is
/// in the refusing state.
struct RefusingGuard {
    active: bool,
    counters: Arc<Counters>,
    service: &'static str,
}

impl RefusingGuard {
    fn new(counters: Arc<Counters>, service: &'static str) -> Self {
        Self {
            active: false,
            counters,
            service,
        }
    }

    fn enter(&mut self) {
        if self.active {
            return;
        }
        self.active = true;
        self.counters
            .breaker_refusing
            .fetch_add(1, Ordering::Relaxed);
        metrics::gauge!("agentenv_vsock_breaker_refusing", "service" => self.service)
            .increment(1.0);
    }

    fn leave(&mut self, elapsed: Option<Duration>) {
        if !self.active {
            return;
        }
        self.active = false;
        self.counters
            .breaker_refusing
            .fetch_sub(1, Ordering::Relaxed);
        metrics::gauge!("agentenv_vsock_breaker_refusing", "service" => self.service)
            .decrement(1.0);
        if let Some(elapsed) = elapsed {
            metrics::histogram!("agentenv_vsock_refusing_duration_seconds", "service" => self.service)
                .record(elapsed.as_secs_f64());
        }
    }
}

impl Drop for RefusingGuard {
    fn drop(&mut self) {
        self.leave(None);
    }
}

/// Point-in-time copy of an endpoint's counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VsockStats {
    pub guest_accepted: u64,
    pub guest_shed_service_cap: u64,
    pub guest_shed_sandbox_cap: u64,
    pub guest_shed_node_cap: u64,
    pub guest_shed_fd_budget: u64,
    pub guest_idle_closed: u64,
    pub guest_lifetime_closed: u64,
    pub breaker_trips: u64,
    pub breaker_reopens: u64,
    /// Services currently unbound because they are saturated.
    pub breaker_refusing: u64,
    /// Closed guest connections still charged to the sandbox's table budget.
    pub guest_lingering: u64,
    pub guest_accept_errors: u64,
    pub host_connected: u64,
    pub host_failed: u64,
    pub host_shed: u64,
}

/// A host-initiated connection to a guest service.
///
/// Holds one of the sandbox's host-connection permits until dropped.
pub struct VsockStream {
    stream: UnixStream,
    lifetime_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    _reset: Arc<ResetHandle>,
    _permit: OwnedSemaphorePermit,
    _gauge: ActiveGuard,
}

impl VsockStream {
    fn expired(self: Pin<&mut Self>, cx: &mut Context<'_>) -> bool {
        self.get_mut()
            .lifetime_sleep
            .as_mut()
            .is_some_and(|sleep| sleep.as_mut().poll(cx).is_ready())
    }

    fn lifetime_error() -> io::Error {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "vsock host connection exceeded its maximum lifetime",
        )
    }
}

impl AsyncRead for VsockStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.as_mut().expired(cx) {
            return Poll::Ready(Err(Self::lifetime_error()));
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for VsockStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.as_mut().expired(cx) {
            return Poll::Ready(Err(Self::lifetime_error()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.as_mut().expired(cx) {
            return Poll::Ready(Err(Self::lifetime_error()));
        }
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.as_mut().expired(cx) {
            return Poll::Ready(Err(Self::lifetime_error()));
        }
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

struct ResetHandle {
    fd: OwnedFd,
}

impl ResetHandle {
    fn new(stream: &UnixStream) -> io::Result<Arc<Self>> {
        // F_DUPFD_CLOEXEC atomically duplicates without leaking the connected
        // socket into Firecracker or other long-lived children; plain dup()
        // would clear FD_CLOEXEC.
        let fd = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Arc::new(Self {
            // SAFETY: fd is a fresh descriptor owned by this handle.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        }))
    }

    fn reset(&self) {
        // SAFETY: fd remains valid until this handle is dropped.
        unsafe {
            libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR);
        }
    }
}

struct Inner {
    id: u64,
    sandbox_id: SandboxId,
    uds_path: PathBuf,
    envd_port: u16,
    connect_timeout: Duration,
    max_connection_lifetime: Duration,
    host_permits: Arc<Semaphore>,
    counters: Arc<Counters>,
    closed: Arc<AtomicBool>,
    generation: AtomicU64,
    /// Serializes listener (re)binding with reset so an old accept loop cannot
    /// rebind after its replacement was published.
    bind_gate: Arc<Mutex<()>>,
    host_streams: Mutex<Vec<std::sync::Weak<ResetHandle>>>,
    handlers: Vec<(ServicePort, Arc<dyn VsockService>)>,
    limits: VsockLimits,
    tasks: Mutex<Vec<AbortHandle>>,
    bound: Mutex<Vec<PathBuf>>,
}

impl Inner {
    fn stop_listeners(&self) {
        for task in self
            .tasks
            .lock()
            .expect("vsock task list poisoned")
            .drain(..)
        {
            task.abort();
        }
        for path in self
            .bound
            .lock()
            .expect("vsock bound list poisoned")
            .drain(..)
        {
            if let Err(err) = std::fs::remove_file(&path) {
                if err.kind() != io::ErrorKind::NotFound {
                    warn!(path = %path.display(), error = %err, "failed to unlink vsock socket");
                }
            }
        }
    }
}

impl Inner {
    fn reset_streams(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let mut streams = self
            .host_streams
            .lock()
            .expect("vsock host stream list poisoned");
        streams.retain(|weak| {
            if let Some(stream) = weak.upgrade() {
                stream.reset();
                true
            } else {
                false
            }
        });
    }

    fn shutdown(&self) {
        self.reset_streams();
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop_listeners();
        info!(
            sandbox_id = %self.sandbox_id,
            endpoint = self.id,
            "vsock endpoint shut down"
        );
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown();
        metrics::gauge!("agentenv_vsock_endpoints").decrement(1.0);
    }
}

/// Handle to one sandbox's vsock broker. Clones share the same endpoint.
#[derive(Clone)]
pub struct VsockEndpoint {
    inner: Arc<Inner>,
}

impl PartialEq for VsockEndpoint {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for VsockEndpoint {}

impl std::fmt::Debug for VsockEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VsockEndpoint")
            .field("id", &self.inner.id)
            .field("sandbox_id", &self.inner.sandbox_id)
            .field("uds_path", &self.inner.uds_path)
            .finish()
    }
}

impl VsockEndpoint {
    /// Binds a listener for every registered service under `work_dir` and
    /// starts the accept loops. Must run inside a Tokio runtime, before the VM
    /// starts or a snapshot is loaded.
    ///
    /// Fails (leaving nothing bound) if any listener cannot be bound.
    pub fn bind(
        sandbox_id: SandboxId,
        work_dir: &Path,
        envd_port: u16,
        limits: &VsockLimits,
        services: &VsockServices,
    ) -> io::Result<Self> {
        Self::bind_with_gate(
            sandbox_id,
            work_dir,
            envd_port,
            limits,
            services,
            Arc::new(Mutex::new(())),
        )
    }

    fn bind_with_gate(
        sandbox_id: SandboxId,
        work_dir: &Path,
        envd_port: u16,
        limits: &VsockLimits,
        services: &VsockServices,
        bind_gate: Arc<Mutex<()>>,
    ) -> io::Result<Self> {
        let uds_path = work_dir.join(UDS_FILE_NAME);
        uds::validate_dial_path(&uds_path)?;
        let counters = Arc::new(Counters::default());
        let registered = services.registered();
        let queued_reserve = registered
            .len()
            .saturating_mul(SERVICE_BACKLOG_RESERVE)
            .min(limits.max_guest_connections.saturating_sub(1));
        let guest_capacity = limits.max_guest_connections.saturating_sub(queued_reserve);
        let service_capacity = limits
            .max_connections_per_service
            .saturating_sub(SERVICE_BACKLOG_RESERVE)
            .max(1);
        let guest_permits = Arc::new(Semaphore::new(guest_capacity));
        let mut bound = Vec::new();
        let mut pending = Vec::new();

        let cleanup = |bound: &[PathBuf]| {
            for path in bound {
                let _ = std::fs::remove_file(path);
            }
        };
        for (port, service) in registered.iter().cloned() {
            match uds::bind_service(&uds_path, port.port()) {
                Ok(listener) => {
                    bound.push(uds::service_socket_path(&uds_path, port.port()));
                    pending.push((port, service, listener));
                }
                Err(err) => {
                    cleanup(&bound);
                    return Err(io::Error::new(
                        err.kind(),
                        format!("bind vsock service {} for {sandbox_id}: {err}", port.name()),
                    ));
                }
            }
        }

        let mut tasks = Vec::with_capacity(pending.len());
        let closed = Arc::new(AtomicBool::new(false));
        let trip = Arc::new(watch::channel(()).0);
        for (port, service, listener) in pending {
            let accept_loop = AcceptLoop {
                sandbox_id,
                port,
                service,
                service_permits: Arc::new(Semaphore::new(service_capacity)),
                guest_permits: Arc::clone(&guest_permits),
                node_permits: Arc::clone(&limits.node_guest_permits),
                fd_budget: limits.fd_budget.clone(),
                idle_timeout: limits.idle_timeout_for(port),
                max_connection_lifetime: limits.max_connection_lifetime,
                counters: Arc::clone(&counters),
                uds_path: uds_path.clone(),
                closed: Arc::clone(&closed),
                bind_gate: Arc::clone(&bind_gate),
                service_cap: service_capacity,
                sandbox_cap: guest_capacity,
                node_total: limits.node_guest_total,
                trip: Arc::clone(&trip),
                refuse_cooldown: limits.refuse_cooldown,
                table_linger: limits.table_linger,
            };
            tasks.push(tokio::spawn(accept_loop.run(listener)).abort_handle());
        }

        let id = NEXT_ENDPOINT_ID.fetch_add(1, Ordering::Relaxed);
        metrics::gauge!("agentenv_vsock_endpoints").increment(1.0);
        info!(
            sandbox_id = %sandbox_id,
            endpoint = id,
            uds_path = %uds_path.display(),
            services = bound.len(),
            "vsock endpoint bound"
        );
        Ok(Self {
            inner: Arc::new(Inner {
                id,
                sandbox_id,
                uds_path,
                envd_port,
                connect_timeout: limits.connect_timeout,
                max_connection_lifetime: limits.max_connection_lifetime,
                host_permits: Arc::new(Semaphore::new(limits.max_host_connections)),
                counters,
                closed,
                generation: AtomicU64::new(0),
                bind_gate,
                host_streams: Mutex::new(Vec::new()),
                handlers: registered,
                limits: limits.clone(),
                tasks: Mutex::new(tasks),
                bound: Mutex::new(bound),
            }),
        })
    }

    /// Process-unique id; a resumed sandbox gets a new one.
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    pub fn sandbox_id(&self) -> SandboxId {
        self.inner.sandbox_id
    }

    /// Guest port that carries envd for this sandbox.
    pub fn envd_port(&self) -> u16 {
        self.inner.envd_port
    }

    /// Firecracker's host-side vsock socket (`<work_dir>/vsock.sock`).
    pub fn uds_path(&self) -> &Path {
        &self.inner.uds_path
    }

    pub fn stats(&self) -> VsockStats {
        let c = &self.inner.counters;
        let load = |v: &AtomicU64| v.load(Ordering::Relaxed);
        VsockStats {
            guest_accepted: load(&c.guest_accepted),
            guest_shed_service_cap: load(&c.guest_shed_service_cap),
            guest_shed_sandbox_cap: load(&c.guest_shed_sandbox_cap),
            guest_shed_node_cap: load(&c.guest_shed_node_cap),
            guest_shed_fd_budget: load(&c.guest_shed_fd_budget),
            guest_idle_closed: load(&c.guest_idle_closed),
            guest_accept_errors: load(&c.guest_accept_errors),
            host_connected: load(&c.host_connected),
            host_failed: load(&c.host_failed),
            guest_lifetime_closed: load(&c.guest_lifetime_closed),
            breaker_trips: load(&c.breaker_trips),
            breaker_reopens: load(&c.breaker_reopens),
            breaker_refusing: load(&c.breaker_refusing),
            guest_lingering: load(&c.guest_lingering),
            host_shed: load(&c.host_shed),
        }
    }

    /// Dials a guest service through Firecracker. Fails immediately when the
    /// sandbox's host-connection budget is exhausted so guest floods cannot
    /// queue host work.
    pub async fn connect(&self, service: HostService) -> io::Result<VsockStream> {
        let inner = &self.inner;
        if inner.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "vsock endpoint is shut down",
            ));
        }
        let Ok(permit) = Arc::clone(&inner.host_permits).try_acquire_owned() else {
            inner.counters.host_shed.fetch_add(1, Ordering::Relaxed);
            metrics::counter!("agentenv_vsock_connections_total", "direction" => "host", "service" => service.name(), "outcome" => "shed_sandbox_cap").increment(1);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "vsock host connection cap reached",
            ));
        };
        let connect_generation = inner.generation.load(Ordering::Acquire);
        let port = match service {
            HostService::Envd => u32::from(inner.envd_port),
            HostService::Shell => SHELL_PORT,
        };
        let started = Instant::now();
        let result = match timeout(
            inner.connect_timeout,
            uds::connect_guest(&inner.uds_path, port, inner.connect_timeout),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "vsock CONNECT handshake exceeded endpoint deadline",
            )),
        };
        let status = if result.is_ok() { "ok" } else { "error" };
        metrics::histogram!("agentenv_vsock_connect_duration_seconds", "service" => service.name(), "status" => status)
            .record(started.elapsed().as_secs_f64());
        match result {
            Ok(stream) => {
                let reset = match ResetHandle::new(&stream) {
                    Ok(reset) => reset,
                    Err(err) => {
                        inner.counters.host_failed.fetch_add(1, Ordering::Relaxed);
                        metrics::counter!("agentenv_vsock_connections_total", "direction" => "host", "service" => service.name(), "outcome" => "connect_error").increment(1);
                        return Err(err);
                    }
                };
                let mut host_streams = inner
                    .host_streams
                    .lock()
                    .expect("vsock host stream list poisoned");
                if inner.closed.load(Ordering::Acquire)
                    || inner.generation.load(Ordering::Acquire) != connect_generation
                {
                    reset.reset();
                    inner.counters.host_failed.fetch_add(1, Ordering::Relaxed);
                    metrics::counter!("agentenv_vsock_connections_total", "direction" => "host", "service" => service.name(), "outcome" => "reset_during_capture").increment(1);
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "vsock connection was reset during capture",
                    ));
                }
                // Streams drop their handle on close; without pruning here the
                // list would grow with every request until the next reset.
                host_streams.retain(|weak| weak.strong_count() > 0);
                host_streams.push(Arc::downgrade(&reset));
                inner
                    .counters
                    .host_connected
                    .fetch_add(1, Ordering::Relaxed);
                metrics::counter!("agentenv_vsock_connections_total", "direction" => "host", "service" => service.name(), "outcome" => "accepted").increment(1);
                debug!(sandbox_id = %inner.sandbox_id, endpoint = inner.id, service = service.name(), "vsock host connection established");
                Ok(VsockStream {
                    stream,
                    lifetime_sleep: (!inner.max_connection_lifetime.is_zero())
                        .then(|| Box::pin(tokio::time::sleep(inner.max_connection_lifetime))),
                    _reset: reset,
                    _permit: permit,
                    _gauge: ActiveGuard::new("host", service.name()),
                })
            }
            Err(err) => {
                inner.counters.host_failed.fetch_add(1, Ordering::Relaxed);
                metrics::counter!("agentenv_vsock_connections_total", "direction" => "host", "service" => service.name(), "outcome" => "connect_error").increment(1);
                Err(err)
            }
        }
    }

    /// Verifies that the guest's vsock relay reaches envd.
    ///
    /// Opens an envd connection through the broker, sends one `GET /health`,
    /// and accepts any `HTTP/1.x 2xx` status line. On a cold boot the relay
    /// starts just after envd, so connect and read failures are retried every
    /// `poll` until `deadline`. Each attempt is bounded so a stalled guest
    /// cannot hold the budget, and its stream is dropped before the next one so
    /// its host-connection permit is released.
    pub async fn probe_envd(&self, deadline: Duration, poll: Duration) -> io::Result<()> {
        const MAX_ATTEMPT: Duration = Duration::from_secs(2);
        let started = Instant::now();
        let poll = poll.max(Duration::from_millis(1));
        let mut last: Option<io::Error> = None;
        while started.elapsed() < deadline {
            let budget = deadline.saturating_sub(started.elapsed()).min(MAX_ATTEMPT);
            match timeout(budget, self.probe_envd_once()).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(err)) => last = Some(err),
                Err(_) => {
                    last = Some(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("envd health probe attempt exceeded {budget:?}"),
                    ));
                }
            }
            let pause = poll.min(deadline.saturating_sub(started.elapsed()));
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
        }
        let cause = last.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("envd probe deadline {deadline:?} elapsed before the first attempt"),
            )
        });
        Err(io::Error::new(
            cause.kind(),
            format!("guest did not answer envd over vsock within {deadline:?}: {cause}"),
        ))
    }

    async fn probe_envd_once(&self) -> io::Result<()> {
        const MAX_STATUS_LINE: usize = 1024;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut stream = self.connect(HostService::Envd).await?;
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: envd\r\nConnection: close\r\n\r\n")
            .await?;
        let mut line = Vec::with_capacity(32);
        let mut byte = [0u8; 1];
        loop {
            if stream.read(&mut byte).await? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "guest closed the vsock connection before an HTTP status line",
                ));
            }
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
            if line.len() >= MAX_STATUS_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "guest sent an oversized HTTP status line",
                ));
            }
        }
        let line =
            std::str::from_utf8(line.strip_suffix(b"\r").unwrap_or(&line)).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "guest sent a non-UTF-8 HTTP status line",
                )
            })?;
        let mut fields = line.split(' ');
        let version = fields.next().unwrap_or_default();
        let http_1x = version
            .strip_prefix("HTTP/1.")
            .is_some_and(|minor| minor.len() == 1 && minor.as_bytes()[0].is_ascii_digit());
        if !http_1x {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("guest envd health check answered a non-HTTP/1.x status line: {line:?}"),
            ));
        }
        let code = fields.next().and_then(|code| code.parse::<u16>().ok());
        match code {
            Some(code) if (200..300).contains(&code) => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("guest envd health check answered {line:?}"),
            )),
        }
    }

    /// Shuts this endpoint down and binds a fresh one in the same work dir,
    /// reusing the bind gate so an old accept loop cannot rebind behind it.
    /// Callers must publish the returned endpoint (route refresh after
    /// capture).
    pub fn reset_connections(&self) -> io::Result<VsockEndpoint> {
        let inner = &self.inner;
        let parent = inner.uds_path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "vsock endpoint path has no parent",
            )
        })?;
        let gate = Arc::clone(&inner.bind_gate);
        let _guard = gate.lock().expect("vsock bind gate poisoned");
        inner.shutdown();
        let services = VsockServices::new();
        for (port, handler) in &inner.handlers {
            services.register(*port, Arc::clone(handler));
        }
        Self::bind_with_gate(
            inner.sandbox_id,
            parent,
            inner.envd_port,
            &inner.limits,
            &services,
            Arc::clone(&gate),
        )
    }

    /// Aborts every accept loop and connection task and unlinks the sockets.
    /// Idempotent; later [`connect`](Self::connect) calls fail.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

enum Shed {
    Service,
    Sandbox,
    Node,
    FdBudget,
}

/// One guest-to-host service of one sandbox.
///
/// Firecracker dials the host listener with a blocking `connect`, creates a
/// connection-table entry only if that succeeds, and keeps a closed connection
/// in its 1023-entry table for [`TABLE_LINGER`] unless the guest closes first,
/// which a hostile guest never does. Accepting and closing excess connections
/// therefore does not protect host-initiated exec/shell connects: the lingering
/// entries themselves fill the table.
///
/// The accept loop is a small state machine instead. It listens while every
/// cap has headroom. When any cap is exhausted (or a race sheds a connection)
/// it stops listening and unlinks the socket path, so Firecracker's `connect`
/// fails immediately and creates no table entry. It rebinds only after the
/// cool-down has elapsed and usage is at or below [`REOPEN_PERCENT`] of every
/// cap. A listener never stays bound with a full backlog.
struct AcceptLoop {
    sandbox_id: SandboxId,
    port: ServicePort,
    service: Arc<dyn VsockService>,
    service_permits: Arc<Semaphore>,
    guest_permits: Arc<Semaphore>,
    node_permits: Arc<Semaphore>,
    fd_budget: FdBudget,
    idle_timeout: Duration,
    max_connection_lifetime: Duration,
    counters: Arc<Counters>,
    uds_path: PathBuf,
    closed: Arc<AtomicBool>,
    bind_gate: Arc<Mutex<()>>,
    service_cap: usize,
    sandbox_cap: usize,
    node_total: usize,
    refuse_cooldown: Duration,
    table_linger: Duration,
    /// Wakes sibling services of the same sandbox when shared capacity runs out.
    trip: Arc<watch::Sender<()>>,
}

type LiveConnections = HashMap<tokio::task::Id, (Arc<Activity>, Instant, AbortHandle)>;

impl AcceptLoop {
    async fn run(self, listener: UnixListener) {
        let mut listener = Some(listener);
        let mut refusing_since: Option<Instant> = None;
        let mut connections: JoinSet<()> = JoinSet::new();
        let mut live: LiveConnections = HashMap::new();
        let sweep_period = [self.idle_timeout, self.max_connection_lifetime]
            .into_iter()
            .filter(|period| !period.is_zero())
            .min()
            .map_or(Duration::from_secs(1), |period| period / 4)
            .clamp(Duration::from_millis(50), Duration::from_secs(1));
        let mut sweep = tokio::time::interval(sweep_period);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reopen = tokio::time::interval(Duration::from_millis(50));
        reopen.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut trip_rx = self.trip.subscribe();
        let mut shed_logged = false;
        let mut refusing_guard = RefusingGuard::new(Arc::clone(&self.counters), self.port.name());
        // Starts the cool-down and closes the listener: queued, not yet
        // accepted connections are closed so no table entry outlives the
        // transition by more than the backlog that existed at that instant.
        macro_rules! start_refusing {
            () => {
                if self.closed.load(Ordering::Acquire) {
                    listener = None;
                } else {
                    let _gate = self.bind_gate.lock().expect("vsock bind gate poisoned");
                    if self.closed.load(Ordering::Acquire) {
                        listener = None;
                    } else if let Some(bound) = listener.take() {
                        // Close the listener first: queued connects are reset by the
                        // kernel and bounded by SERVICE_BACKLOG_RESERVE. Keeping it
                        // bound while draining would let the guest refill the queue
                        // and create unaccounted Firecracker table entries.
                        drop(bound);
                        let _ = std::fs::remove_file(uds::service_socket_path(
                            &self.uds_path,
                            self.port.port(),
                        ));
                        refusing_since = Some(Instant::now());
                        self.trip.send_replace(());
                        refusing_guard.enter();
                        self.counters.breaker_trips.fetch_add(1, Ordering::Relaxed);
                        metrics::counter!("agentenv_vsock_breaker_transitions_total", "service" => self.port.name(), "to" => "refusing").increment(1);
                        info!(sandbox_id = %self.sandbox_id, service = self.port.name(), "vsock service saturated; refusing connects");
                    }
                }
            };
        }

        loop {
            tokio::select! {
                accepted = async {
                    match listener.as_ref() {
                        Some(bound) => bound.accept().await,
                        None => std::future::pending().await,
                    }
                }, if listener.is_some() => match accepted {
                    Ok((stream, _)) => {
                        self.admit(stream, &mut connections, &mut live, &mut shed_logged);
                        if self.at_capacity() || shed_logged {
                            start_refusing!();
                        }
                    }
                    Err(err) if is_transient_accept_error(&err) => {
                        self.counters.guest_accept_errors.fetch_add(1, Ordering::Relaxed);
                        metrics::counter!("agentenv_vsock_accept_errors_total", "service" => self.port.name()).increment(1);
                        warn!(sandbox_id = %self.sandbox_id, service = self.port.name(), error = %err, "vsock accept failed; backing off");
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                    }
                    Err(err) => {
                        error!(sandbox_id = %self.sandbox_id, service = self.port.name(), error = %err, "vsock listener failed; service unavailable for this sandbox");
                        break;
                    }
                },
                Some(done) = connections.join_next_with_id() => match done {
                    Ok((id, ())) => { live.remove(&id); }
                    Err(err) => {
                        live.remove(&err.id());
                        if err.is_panic() {
                            error!(sandbox_id = %self.sandbox_id, service = self.port.name(), "vsock service handler panicked");
                        }
                    }
                },
                Ok(()) = trip_rx.changed(), if listener.is_some() => {
                    if self.at_capacity() {
                        start_refusing!();
                    }
                },
                _ = reopen.tick(), if listener.is_none() => {
                    let _gate = self.bind_gate.lock().expect("vsock bind gate poisoned");
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    let since = refusing_since.expect("refusing implies a start time");
                    if since.elapsed() >= self.refuse_cooldown
                        && self.has_headroom()
                    {
                        match uds::bind_service(&self.uds_path, self.port.port()) {
                            Ok(bound) => {
                                listener = Some(bound);
                                refusing_since = None;
                                shed_logged = false;
                                self.counters.breaker_reopens.fetch_add(1, Ordering::Relaxed);
                                refusing_guard.leave(Some(since.elapsed()));
                                metrics::counter!("agentenv_vsock_breaker_transitions_total", "service" => self.port.name(), "to" => "listening").increment(1);
                                info!(sandbox_id = %self.sandbox_id, service = self.port.name(), "vsock service reopened");
                            }
                            Err(err) => {
                                warn!(sandbox_id = %self.sandbox_id, service = self.port.name(), error = %err, "failed to rebind vsock service; staying closed");
                            }
                        }
                    }
                },
                _ = sweep.tick() => {
                    for (activity, accepted_at, handle) in live.values() {
                        if !self.idle_timeout.is_zero() && activity.idle_for() >= self.idle_timeout {
                            handle.abort();
                            self.counters.guest_idle_closed.fetch_add(1, Ordering::Relaxed);
                            metrics::counter!("agentenv_vsock_connections_total", "direction" => "guest", "service" => self.port.name(), "outcome" => "idle_closed").increment(1);
                        } else if !self.max_connection_lifetime.is_zero()
                            && accepted_at.elapsed() >= self.max_connection_lifetime
                        {
                            handle.abort();
                            self.counters.guest_lifetime_closed.fetch_add(1, Ordering::Relaxed);
                            metrics::counter!("agentenv_vsock_connections_total", "direction" => "guest", "service" => self.port.name(), "outcome" => "lifetime_closed").increment(1);
                        }
                    }
                }
            }
        }
    }

    /// True when the next connection could not be admitted.
    fn at_capacity(&self) -> bool {
        self.service_permits.available_permits() == 0
            || self.guest_permits.available_permits() == 0
            || self.node_permits.available_permits() == 0
            || self.fd_budget.available() < FDS_PER_GUEST_CONNECTION as usize
    }

    /// True when every cap is at or below [`REOPEN_PERCENT`] of its size.
    fn has_headroom(&self) -> bool {
        let free_enough = |available: usize, total: usize| {
            total == 0 || (total - available.min(total)) * 100 <= total * REOPEN_PERCENT
        };
        free_enough(self.service_permits.available_permits(), self.service_cap)
            && free_enough(self.guest_permits.available_permits(), self.sandbox_cap)
            && free_enough(self.node_permits.available_permits(), self.node_total)
            && free_enough(self.fd_budget.available(), self.fd_budget.total())
    }

    fn admit(
        &self,
        stream: UnixStream,
        connections: &mut JoinSet<()>,
        live: &mut LiveConnections,
        shed_logged: &mut bool,
    ) {
        let permits = match self.try_permits() {
            Ok(permits) => permits,
            Err(reason) => {
                let (counter, outcome) = match reason {
                    Shed::Service => (&self.counters.guest_shed_service_cap, "shed_service_cap"),
                    Shed::Sandbox => (&self.counters.guest_shed_sandbox_cap, "shed_sandbox_cap"),
                    Shed::Node => (&self.counters.guest_shed_node_cap, "shed_node_cap"),
                    Shed::FdBudget => (&self.counters.guest_shed_fd_budget, "shed_fd_budget"),
                };
                counter.fetch_add(1, Ordering::Relaxed);
                metrics::counter!("agentenv_vsock_connections_total", "direction" => "guest", "service" => self.port.name(), "outcome" => outcome).increment(1);
                warn!(sandbox_id = %self.sandbox_id, service = self.port.name(), outcome, "shed a guest vsock connection after a capacity race");
                // Only reached when another service or sandbox consumed the
                // shared headroom since the last check; `run` then starts
                // refusing so the race cannot repeat.
                *shed_logged = true;
                drop(stream);
                return;
            }
        };
        self.counters.guest_accepted.fetch_add(1, Ordering::Relaxed);
        metrics::counter!("agentenv_vsock_connections_total", "direction" => "guest", "service" => self.port.name(), "outcome" => "accepted").increment(1);

        let activity = Activity::new();
        activity.touch();
        let connection = GuestConnection::new(
            self.sandbox_id,
            self.port,
            stream,
            Arc::clone(&activity),
            permits,
        );
        let service = Arc::clone(&self.service);
        let handle = connections.spawn(async move { service.serve(connection).await });
        live.insert(handle.id(), (activity, Instant::now(), handle));
    }

    fn try_permits(&self) -> Result<AdmissionPermits, Shed> {
        let service = Arc::clone(&self.service_permits)
            .try_acquire_owned()
            .map_err(|_| Shed::Service)?;
        let sandbox = Arc::clone(&self.guest_permits)
            .try_acquire_owned()
            .map_err(|_| Shed::Sandbox)?;
        let node = Arc::clone(&self.node_permits)
            .try_acquire_owned()
            .map_err(|_| Shed::Node)?;
        let fds = self.fd_budget.try_take().ok_or(Shed::FdBudget)?;
        Ok(AdmissionPermits {
            _service: service,
            sandbox: Some(sandbox),
            _node: node,
            _fds: fds,
            linger: self.table_linger,
            counters: Arc::clone(&self.counters),
        })
    }
}

fn is_transient_accept_error(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM | libc::ECONNABORTED)
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// Echoes every byte back until the peer closes.
    struct Echo;

    #[async_trait]
    impl VsockService for Echo {
        async fn serve(&self, mut connection: GuestConnection) {
            let mut buf = [0u8; 1024];
            loop {
                match connection.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if connection.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Holds every connection open without reading or writing.
    struct Hold;

    #[async_trait]
    impl VsockService for Hold {
        async fn serve(&self, _connection: GuestConnection) {
            std::future::pending::<()>().await;
        }
    }

    struct Panics;

    #[async_trait]
    impl VsockService for Panics {
        async fn serve(&self, _connection: GuestConnection) {
            panic!("handler bug");
        }
    }

    fn limits() -> VsockLimits {
        VsockLimits {
            max_guest_connections: 32,
            max_connections_per_service: 16,
            max_host_connections: 4,
            idle_timeout: Duration::from_secs(30),
            service_idle_timeouts: [Duration::from_secs(30); 3],
            max_connection_lifetime: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(2),
            node_guest_permits: Arc::new(Semaphore::new(64)),
            fd_budget: FdBudget::new(1_000_000),
            node_guest_total: 64,
            refuse_cooldown: Duration::from_millis(100),
            table_linger: Duration::ZERO,
        }
    }

    fn services(port: ServicePort, service: impl VsockService) -> VsockServices {
        let services = VsockServices::new();
        services.register(port, Arc::new(service));
        services
    }

    fn bind(
        dir: &Path,
        limits: &VsockLimits,
        services: &VsockServices,
    ) -> io::Result<VsockEndpoint> {
        VsockEndpoint::bind(SandboxId::new(), dir, 49983, limits, services)
    }

    /// What Firecracker does for a guest-initiated connection.
    async fn dial(endpoint: &VsockEndpoint, port: ServicePort) -> io::Result<UnixStream> {
        UnixStream::connect(uds::service_socket_path(endpoint.uds_path(), port.port())).await
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..200 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    /// Reads until the peer closes: unlike `Hold`, it observes EOF, so closing
    /// the client releases the connection's permits.
    struct ReadToEof;

    #[async_trait]
    impl VsockService for ReadToEof {
        async fn serve(&self, mut connection: GuestConnection) {
            let mut buf = [0u8; 64];
            while matches!(connection.read(&mut buf).await, Ok(n) if n > 0) {}
        }
    }

    async fn wait_stats(endpoint: &VsockEndpoint, what: &str, pred: impl Fn(&VsockStats) -> bool) {
        for _ in 0..300 {
            if pred(&endpoint.stats()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}: not reached; stats = {:?}", endpoint.stats());
    }

    async fn is_closed(stream: &mut UnixStream) -> bool {
        let mut byte = [0u8; 1];
        matches!(
            tokio::time::timeout(Duration::from_secs(2), stream.read(&mut byte)).await,
            Ok(Ok(0)) | Ok(Err(_))
        )
    }

    #[tokio::test]
    async fn binds_only_registered_ports_with_private_mode_and_serves_them() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();

        let git = uds::service_socket_path(endpoint.uds_path(), 5000);
        let mode = std::fs::metadata(&git).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o077,
            0,
            "service socket must not be group/world accessible: {mode:o}"
        );
        for unregistered in [5001u32, 5003, 5004, 49983] {
            assert!(!uds::service_socket_path(endpoint.uds_path(), unregistered).exists());
        }

        let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        stream.write_all(b"hello").await.unwrap();
        let mut reply = [0u8; 5];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"hello");
        assert!(dial(&endpoint, ServicePort::CacheProxy).await.is_err());
        assert_eq!(endpoint.stats().guest_accepted, 1);
    }

    #[tokio::test]
    async fn shutdown_aborts_connections_and_unlinks_sockets() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();
        let path = uds::service_socket_path(endpoint.uds_path(), 5000);
        let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        stream.write_all(b"x").await.unwrap();
        stream.read_exact(&mut [0u8; 1]).await.unwrap();

        endpoint.shutdown();
        endpoint.shutdown();

        assert!(!path.exists());
        assert!(
            is_closed(&mut stream).await,
            "live connection must be reset"
        );
        let err = endpoint.connect(HostService::Envd).await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    }

    #[tokio::test]
    async fn dropping_the_last_clone_unlinks_sockets() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();
        let path = uds::service_socket_path(endpoint.uds_path(), 5000);
        let clone = endpoint.clone();
        drop(endpoint);
        assert!(path.exists());
        drop(clone);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn failed_bind_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(Echo));
        services.register(ServicePort::CacheProxy, Arc::new(Echo));
        // A regular file squats on the second port's socket path.
        let squatter = uds::service_socket_path(&dir.path().join(UDS_FILE_NAME), 5001);
        std::fs::write(&squatter, b"not a socket").unwrap();

        assert!(bind(dir.path(), &limits(), &services).is_err());

        assert!(!uds::service_socket_path(&dir.path().join(UDS_FILE_NAME), 5000).exists());
        assert_eq!(std::fs::read(&squatter).unwrap(), b"not a socket");
    }

    #[tokio::test]
    async fn symlink_at_a_socket_path_is_refused_and_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let link = uds::service_socket_path(&dir.path().join(UDS_FILE_NAME), 5000);
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo)
        )
        .is_err());

        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[tokio::test]
    async fn live_socket_is_not_stolen_and_stale_socket_is_replaced() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let first = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();
        let err = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .err()
        .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        // The first endpoint is untouched.
        let mut stream = dial(&first, ServicePort::GitMirror).await.unwrap();
        stream.write_all(b"a").await.unwrap();
        stream.read_exact(&mut [0u8; 1]).await.unwrap();

        // A crashed predecessor leaves a socket file nobody listens on.
        let stale_dir = tempfile::tempdir().unwrap();
        let stale_path = uds::service_socket_path(&stale_dir.path().join(UDS_FILE_NAME), 5000);
        drop(std::os::unix::net::UnixListener::bind(&stale_path).unwrap());
        assert!(stale_path.exists());
        let second = bind(
            stale_dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();
        let mut stream = dial(&second, ServicePort::GitMirror).await.unwrap();
        stream.write_all(b"b").await.unwrap();
        stream.read_exact(&mut [0u8; 1]).await.unwrap();
    }

    #[tokio::test]
    async fn per_service_sandbox_and_node_caps_shed_current_thread() {
        caps_scenario().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn per_service_sandbox_and_node_caps_shed_multi_thread() {
        caps_scenario().await;
    }

    async fn caps_scenario() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(ReadToEof));
        services.register(ServicePort::CacheProxy, Arc::new(Hold));
        services.register(ServicePort::HostServices, Arc::new(Hold));
        let mut limits = limits();
        limits.max_guest_connections = 40;
        limits.max_connections_per_service = 12;
        limits.node_guest_permits = Arc::new(Semaphore::new(5));
        limits.node_guest_total = 5;
        let endpoint = bind(dir.path(), &limits, &services).unwrap();

        // Service cap: the third git connection exhausts it, so the service
        // stops listening instead of accepting and closing a fourth.
        let mut git = Vec::new();
        for _ in 0..3 {
            let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            git.push(stream);
            let expected = git.len() as u64;
            wait_stats(&endpoint, "git accepted", |s| s.guest_accepted >= expected).await;
        }
        wait_stats(&endpoint, "git refusing", |s| s.breaker_refusing == 1).await;
        assert!(dial(&endpoint, ServicePort::GitMirror).await.is_err());
        // Cache is independent of git's per-service cap.
        let mut cache = vec![dial(&endpoint, ServicePort::CacheProxy).await.unwrap()];
        wait_stats(&endpoint, "cache accepted", |s| s.guest_accepted >= 4).await;

        // Node cap (5): the second cache connection exhausts it, so every
        // service of the sandbox refuses (git already did, cache and host-services
        // follow through the trip signal).
        cache.push(dial(&endpoint, ServicePort::CacheProxy).await.unwrap());
        wait_stats(&endpoint, "all refusing", |s| s.breaker_refusing == 3).await;
        assert!(dial(&endpoint, ServicePort::CacheProxy).await.is_err());
        assert!(dial(&endpoint, ServicePort::HostServices).await.is_err());
        let stats = endpoint.stats();
        assert_eq!(stats.guest_accepted, 5);
        assert_eq!(
            stats.guest_shed_service_cap + stats.guest_shed_sandbox_cap + stats.guest_shed_node_cap,
            0,
            "refusing replaces accept-then-close: {stats:?}"
        );
        assert_eq!(limits.node_guest_permits.available_permits(), 0);

        // Closing a git connection the handler observes frees its permits; once
        // usage is at or below the reopen watermark the services bind again.
        drop(git.pop());
        wait_until(|| limits.node_guest_permits.available_permits() == 1).await;
        wait_stats(&endpoint, "reopened", |s| {
            s.breaker_reopens >= 1 && s.breaker_refusing < 3
        })
        .await;
        let reopened = loop {
            if let Ok(stream) = dial(&endpoint, ServicePort::CacheProxy).await {
                break stream;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        cache.push(reopened);
        wait_stats(&endpoint, "sixth accepted", |s| s.guest_accepted == 6).await;
        assert_eq!(limits.node_guest_permits.available_permits(), 0);
    }

    #[tokio::test]
    async fn sandbox_cap_counts_all_services() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(Hold));
        services.register(ServicePort::CacheProxy, Arc::new(Hold));
        let mut limits = limits();
        limits.max_guest_connections = 21;
        limits.max_connections_per_service = 12;
        let endpoint = bind(dir.path(), &limits, &services).unwrap();

        let mut open = vec![
            dial(&endpoint, ServicePort::GitMirror).await.unwrap(),
            dial(&endpoint, ServicePort::GitMirror).await.unwrap(),
        ];
        wait_until(|| endpoint.stats().guest_accepted == 2).await;
        open.push(dial(&endpoint, ServicePort::CacheProxy).await.unwrap());
        wait_stats(&endpoint, "both services refuse", |s| {
            s.breaker_refusing == 2
        })
        .await;
        // The sandbox total is shared: neither service accepts a fourth.
        assert!(dial(&endpoint, ServicePort::CacheProxy).await.is_err());
        assert!(dial(&endpoint, ServicePort::GitMirror).await.is_err());
        assert_eq!(endpoint.stats().guest_shed_sandbox_cap, 0);
        open.clear();
    }

    /// A saturated service stops listening and only comes back once usage is at
    /// or below 80% of its cap, so it cannot flap at the boundary.
    #[tokio::test]
    async fn refusing_service_reopens_only_below_the_watermark() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let mut limits = limits();
        limits.max_guest_connections = 100;
        limits.max_connections_per_service = 19;
        let endpoint = bind(
            dir.path(),
            &limits,
            &services(ServicePort::GitMirror, ReadToEof),
        )
        .unwrap();

        let mut held = Vec::new();
        for _ in 0..10 {
            held.push(dial(&endpoint, ServicePort::GitMirror).await.unwrap());
            let expected = held.len() as u64;
            wait_stats(&endpoint, "accepted", |s| s.guest_accepted >= expected).await;
        }
        wait_stats(&endpoint, "tripped", |s| s.breaker_trips == 1).await;
        assert!(dial(&endpoint, ServicePort::GitMirror).await.is_err());

        // 9/10 in use is above the 80% watermark: still refusing after the
        // cool-down has long elapsed.
        drop(held.pop());
        tokio::time::sleep(limits.refuse_cooldown * 4).await;
        assert_eq!(endpoint.stats().breaker_reopens, 0);
        assert!(dial(&endpoint, ServicePort::GitMirror).await.is_err());

        // 8/10 is at the watermark: the service reopens, exactly once.
        drop(held.pop());
        wait_stats(&endpoint, "reopened", |s| s.breaker_reopens == 1).await;
        held.push(dial(&endpoint, ServicePort::GitMirror).await.unwrap());
        held.push(dial(&endpoint, ServicePort::GitMirror).await.unwrap());
        wait_stats(&endpoint, "tripped again", |s| s.breaker_trips == 2).await;
        assert_eq!(endpoint.stats().breaker_reopens, 1);
    }

    /// Saturating one service refuses only that service; the others keep
    /// listening until the shared per-sandbox total is reached.
    #[tokio::test]
    async fn saturating_one_service_does_not_refuse_the_others() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(ReadToEof));
        services.register(ServicePort::CacheProxy, Arc::new(ReadToEof));
        let mut limits = limits();
        limits.max_guest_connections = 100;
        limits.max_connections_per_service = 12;
        let endpoint = bind(dir.path(), &limits, &services).unwrap();

        let mut git = Vec::new();
        for _ in 0..3 {
            let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            git.push(stream);
            let expected = git.len() as u64;
            wait_stats(&endpoint, "git accepted", |s| s.guest_accepted >= expected).await;
        }
        wait_stats(&endpoint, "git refusing", |s| s.breaker_refusing == 1).await;
        assert!(dial(&endpoint, ServicePort::GitMirror).await.is_err());
        let cache = dial(&endpoint, ServicePort::CacheProxy).await.unwrap();
        wait_stats(&endpoint, "cache accepted", |s| s.guest_accepted == 4).await;
        assert_eq!(endpoint.stats().breaker_refusing, 1);
        drop(cache);
    }

    #[tokio::test]
    async fn idle_guest_connections_are_closed_but_active_ones_survive() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let mut limits = limits();
        limits.service_idle_timeouts[0] = Duration::from_millis(300);
        let endpoint = bind(dir.path(), &limits, &services(ServicePort::GitMirror, Echo)).unwrap();

        let mut idle = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        let mut busy = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        for _ in 0..8 {
            busy.write_all(b"k").await.unwrap();
            busy.read_exact(&mut [0u8; 1]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        assert!(
            is_closed(&mut idle).await,
            "slow-loris connection must be reaped"
        );
        assert!(endpoint.stats().guest_idle_closed >= 1);
        busy.write_all(b"k").await.unwrap();
        busy.read_exact(&mut [0u8; 1]).await.unwrap();
    }

    #[tokio::test]
    async fn fully_closed_guest_connection_is_reclaimed_when_upstream_stays_open() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let mut limits = limits();
        limits.max_guest_connections = 1;
        limits.max_connections_per_service = 1;
        limits.idle_timeout = Duration::from_secs(10);
        limits.max_connection_lifetime = Duration::from_millis(300);
        // Hold intentionally never observes guest EOF: it models a keep-alive
        // upstream whose other side remains open after the guest closes.
        let endpoint = bind(dir.path(), &limits, &services(ServicePort::GitMirror, Hold)).unwrap();

        let first = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        wait_until(|| endpoint.stats().guest_accepted == 1).await;
        drop(first);

        // Firecracker 1.15.1 can turn a guest full-close into a half-close at
        // the host UDS boundary. Lifetime expiry, not EOF observation, must
        // reclaim the permit and close the handler.
        wait_until(|| endpoint.stats().guest_lifetime_closed >= 1).await;
        wait_stats(&endpoint, "reopened", |s| s.breaker_reopens >= 1).await;
        let second = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
        drop(second);
        wait_until(|| endpoint.stats().guest_accepted == 2).await;
    }

    #[tokio::test]
    async fn handler_panics_do_not_stop_the_accept_loop() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Panics),
        )
        .unwrap();
        for _ in 0..3 {
            let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
            assert!(is_closed(&mut stream).await);
        }
        assert_eq!(endpoint.stats().guest_accepted, 3);
    }

    #[tokio::test]
    async fn reaped_connections_release_every_permit() {
        let _light = crate::sandbox::vsock::FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = bind(
            dir.path(),
            &limits(),
            &services(ServicePort::GitMirror, Echo),
        )
        .unwrap();
        // Far more sequential connections than any cap: only leaks would shed.
        for _ in 0..64 {
            let mut stream = dial(&endpoint, ServicePort::GitMirror).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            stream.read_exact(&mut [0u8; 1]).await.unwrap();
        }
        wait_until(|| endpoint.stats().guest_accepted == 64).await;
        let stats = endpoint.stats();
        assert_eq!(
            stats.guest_shed_service_cap + stats.guest_shed_sandbox_cap,
            0
        );
    }
}

/// Broker behavior against the fake Firecracker muxer: handshake, caps under
/// flood, and snapshot resets.
#[cfg(test)]
mod muxer_tests {
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::sandbox::vsock::fixture::FakeMuxer;

    const ENVD_PORT: u16 = 49983;

    use crate::sandbox::vsock::FD_HEAVY as HEAVY;

    /// Test-only low-limit budget equivalent to the child-process `ulimit -n
    /// 512` proof. The library test harness raises its own soft limit so the
    /// 944-test run is not an FD-contention experiment.
    fn process_budget() -> FdBudget {
        FdBudget::from_nofile_limit(512, 40, 128)
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    struct Hold;

    #[async_trait]
    impl VsockService for Hold {
        async fn serve(&self, mut connection: GuestConnection) {
            // Echo until the peer goes away so admitted connections are usable.
            let mut buf = [0u8; 64];
            while let Ok(n) = connection.read(&mut buf).await {
                if n == 0 || connection.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
        }
    }

    fn limits(guest: usize, per_service: usize, host: usize) -> VsockLimits {
        VsockLimits {
            max_guest_connections: guest,
            max_connections_per_service: per_service,
            max_host_connections: host,
            idle_timeout: Duration::from_secs(30),
            service_idle_timeouts: [Duration::from_secs(30); 3],
            max_connection_lifetime: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(2),
            node_guest_permits: Arc::new(Semaphore::new(100_000)),
            fd_budget: FdBudget::new(1_000_000),
            node_guest_total: 100_000,
            refuse_cooldown: Duration::from_millis(100),
            table_linger: Duration::ZERO,
        }
    }

    fn broker(dir: &Path, limits: &VsockLimits) -> VsockEndpoint {
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(Hold));
        VsockEndpoint::bind(SandboxId::new(), dir, ENVD_PORT, limits, &services).unwrap()
    }

    /// Guest side of envd: accepts host connections and echoes.
    fn spawn_guest_echo(listener: crate::sandbox::vsock::fixture::GuestListener) {
        tokio::spawn(async move {
            while let Ok(mut stream) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 || stream.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
    }

    #[tokio::test]
    async fn host_connect_streams_both_ways_without_half_close() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        let listener = muxer.guest_listen(u32::from(ENVD_PORT)).unwrap();
        let guest = tokio::spawn(async move {
            let mut stream = listener.accept().await.unwrap();
            let mut request = [0u8; 4];
            stream.read_exact(&mut request).await.unwrap();
            stream
                .write_all(&request.to_ascii_uppercase())
                .await
                .unwrap();
        });

        let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.unwrap();
        guest.await.unwrap();

        assert_eq!(&reply, b"PING");
        assert_eq!(endpoint.stats().host_connected, 1);
    }

    /// Guest side of the relay: answers one request per connection with `status`.
    fn spawn_guest_health(
        listener: crate::sandbox::vsock::fixture::GuestListener,
        status: &'static str,
    ) {
        tokio::spawn(async move {
            while let Ok(mut stream) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0u8; 1024];
                    let _ = stream.read(&mut request).await;
                    let _ = stream.write_all(status.as_bytes()).await;
                });
            }
        });
    }

    #[tokio::test]
    async fn envd_probe_accepts_a_2xx_status() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_health(
            muxer.guest_listen(u32::from(ENVD_PORT)).unwrap(),
            "HTTP/1.1 204 No Content\r\n\r\n",
        );

        endpoint
            .probe_envd(Duration::from_secs(2), Duration::from_millis(20))
            .await
            .expect("a guest relay that answers 204 must pass the probe");
        assert!(endpoint.stats().host_connected >= 1);
    }

    #[tokio::test]
    async fn envd_probe_retries_until_the_relay_starts() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = Arc::new(FakeMuxer::new(dir.path()).unwrap());
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        let delayed = Arc::clone(&muxer);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            spawn_guest_health(
                delayed.guest_listen(u32::from(ENVD_PORT)).unwrap(),
                "HTTP/1.1 204 No Content\r\n\r\n",
            );
        });

        let started = Instant::now();
        endpoint
            .probe_envd(Duration::from_secs(2), Duration::from_millis(20))
            .await
            .expect("the probe must retry until the relay listener exists");
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "the probe succeeded before the listener appeared"
        );
    }

    #[tokio::test]
    async fn envd_probe_fails_with_the_connect_cause_when_nothing_listens() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let _muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));

        let started = Instant::now();
        let err = endpoint
            .probe_envd(Duration::from_millis(400), Duration::from_millis(20))
            .await
            .expect_err("no guest relay must fail the probe");
        assert!(started.elapsed() >= Duration::from_millis(350));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the probe overran its deadline: {:?}",
            started.elapsed()
        );
        assert!(
            err.to_string().contains("CONNECT acknowledgement"),
            "the probe must keep the last attempt's cause: {err}"
        );
    }

    #[tokio::test]
    async fn envd_probe_rejects_a_non_2xx_status() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_health(
            muxer.guest_listen(u32::from(ENVD_PORT)).unwrap(),
            "HTTP/1.1 502 Bad Gateway\r\n\r\n",
        );

        let err = endpoint
            .probe_envd(Duration::from_millis(150), Duration::from_millis(20))
            .await
            .expect_err("a 502 must fail the probe");
        assert!(
            err.to_string().contains("502"),
            "the error must name the answered status: {err}"
        );
    }

    #[tokio::test]
    async fn envd_probe_releases_its_host_permit() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 1));
        let permits = Arc::clone(&endpoint.inner.host_permits);
        assert_eq!(permits.available_permits(), 1);

        endpoint
            .probe_envd(Duration::from_millis(120), Duration::from_millis(20))
            .await
            .expect_err("nothing listens in the guest");
        assert_eq!(
            permits.available_permits(),
            1,
            "a failed probe leaked its host permit"
        );

        spawn_guest_health(
            muxer.guest_listen(u32::from(ENVD_PORT)).unwrap(),
            "HTTP/1.1 204 No Content\r\n\r\n",
        );
        endpoint
            .probe_envd(Duration::from_secs(1), Duration::from_millis(20))
            .await
            .expect("the probe must pass once the guest answers");
        assert_eq!(
            permits.available_permits(),
            1,
            "a successful probe leaked its host permit"
        );
    }

    #[tokio::test]
    async fn closed_host_connections_are_not_tracked_for_reset() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        for _ in 0..64 {
            let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            let mut reply = [0_u8; 1];
            stream.read_exact(&mut reply).await.unwrap();
        }

        let tracked = endpoint.inner.host_streams.lock().unwrap().len();
        assert!(
            tracked <= 1,
            "tracking grew with request count: {tracked} entries after 64 sequential requests"
        );
    }

    #[tokio::test]
    async fn bind_rejects_a_work_dir_whose_dial_path_exceeds_sun_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut deep = dir.path().to_path_buf();
        while deep.as_os_str().len() < 100 {
            deep.push("d".repeat(20));
        }
        std::fs::create_dir_all(&deep).unwrap();

        // No guest-to-host services are registered, so the only socket the
        // host ever dials is `<work dir>/vsock.sock`.
        let error = VsockEndpoint::bind(
            SandboxId::new(),
            &deep,
            ENVD_PORT,
            &limits(8, 4, 4),
            &VsockServices::new(),
        )
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("sun_path"), "{error}");
    }

    #[tokio::test]
    async fn reset_handle_dup_preserves_cloexec() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let handle = ResetHandle::new(&stream).unwrap();
        let flags = unsafe { libc::fcntl(handle.fd.as_raw_fd(), libc::F_GETFD) };
        assert!(
            flags >= 0,
            "fcntl F_GETFD failed: {}",
            io::Error::last_os_error()
        );
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }

    #[tokio::test]
    async fn reset_rejects_a_connect_that_finishes_after_reset() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = Arc::new(FakeMuxer::new(dir.path()).unwrap());
        muxer.set_ack_delay(Duration::from_millis(300));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        let connecting = endpoint.clone();
        let connect = tokio::spawn(async move { connecting.connect(HostService::Envd).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _fresh = endpoint.reset_connections().unwrap();
        let result = connect.await.unwrap();
        assert!(
            result.is_err(),
            "a connect completing after reset must be rejected"
        );
    }

    #[tokio::test]
    async fn reset_connections_closes_host_streams_and_rebinds_services() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        let mut old = endpoint.connect(HostService::Envd).await.unwrap();
        old.write_all(b"old").await.unwrap();
        let mut old_reply = [0_u8; 3];
        old.read_exact(&mut old_reply).await.unwrap();

        let fresh = endpoint.reset_connections().unwrap();
        let mut buf = [0_u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(1), old.read(&mut buf))
            .await
            .expect("capture reset must wake the old stream");
        assert!(matches!(closed, Ok(0) | Err(_)));

        let mut new_stream = fresh.connect(HostService::Envd).await.unwrap();
        new_stream.write_all(b"new").await.unwrap();
        let mut new_reply = [0_u8; 3];
        new_stream.read_exact(&mut new_reply).await.unwrap();
        assert_eq!(&new_reply, b"new");
        assert_eq!(fresh.stats().host_failed, 0);

        // Guest listeners were rebound by the reset, not just the host side.
        let mut guest = muxer
            .guest_dial(ServicePort::GitMirror.port())
            .await
            .unwrap();
        guest.write_all(b"g").await.unwrap();
    }

    struct DrainEof;

    #[async_trait::async_trait]
    impl VsockService for DrainEof {
        async fn serve(&self, mut connection: GuestConnection) {
            let mut buf = [0u8; 64];
            while matches!(connection.read(&mut buf).await, Ok(n) if n > 0) {}
        }
    }

    #[tokio::test]
    async fn reset_keeps_the_breaker_reopenable() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(DrainEof));
        let endpoint = VsockEndpoint::bind(
            SandboxId::new(),
            dir.path(),
            ENVD_PORT,
            &limits(32, 10, 4),
            &services,
        )
        .unwrap();
        let fresh = endpoint.reset_connections().unwrap();
        spawn_guest_echo(muxer.guest_listen(ServicePort::GitMirror.port()).unwrap());

        let mut conn = muxer
            .guest_dial(ServicePort::GitMirror.port())
            .await
            .unwrap();
        conn.write_all(b"x").await.unwrap();
        for _ in 0..100 {
            if fresh.stats().breaker_trips > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(fresh.stats().breaker_trips > 0, "service did not trip");

        drop(conn);
        for _ in 0..200 {
            if fresh.stats().breaker_reopens > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            fresh.stats().breaker_reopens > 0,
            "breaker never reopened after capture reset: {:?}",
            fresh.stats()
        );
        let _again = muxer
            .guest_dial(ServicePort::GitMirror.port())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn silent_host_stream_wakes_at_lifetime_deadline() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let mut limits = limits(8, 4, 4);
        limits.max_connection_lifetime = Duration::from_millis(50);
        let endpoint = broker(dir.path(), &limits);
        let listener = muxer.guest_listen(u32::from(ENVD_PORT)).unwrap();
        tokio::spawn(async move {
            let _guest = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
        let started = Instant::now();
        let err = stream.read(&mut [0_u8; 1]).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn host_connect_fails_when_nothing_listens_in_the_guest() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let _muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));

        assert!(endpoint.connect(HostService::Shell).await.is_err());
        assert_eq!(endpoint.stats().host_failed, 1);
        // The failed attempt released its permit.
        for _ in 0..8 {
            assert!(endpoint.connect(HostService::Shell).await.is_err());
        }
        assert_eq!(endpoint.stats().host_shed, 0);
    }

    #[tokio::test]
    async fn host_cap_sheds_without_queueing_and_recovers() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 2));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        let first = endpoint.connect(HostService::Envd).await.unwrap();
        let second = endpoint.connect(HostService::Envd).await.unwrap();
        let started = Instant::now();
        let err = endpoint.connect(HostService::Envd).await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "must not wait for a slot"
        );
        assert_eq!(endpoint.stats().host_shed, 1);

        drop(first);
        let third = endpoint.connect(HostService::Envd).await.unwrap();
        drop((second, third));
    }

    #[tokio::test]
    async fn malformed_or_oversized_acknowledgement_is_rejected() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        for reply in [
            b"ERR nope\n".to_vec(),
            b"OK \n".to_vec(),
            b"OK 12x\n".to_vec(),
            vec![b'O'; 4096],
            b"OK 1073741824\r\nOK 1\n".to_vec(),
        ] {
            muxer.set_ack_reply(Some(reply.clone()));
            assert!(
                endpoint.connect(HostService::Envd).await.is_err(),
                "accepted bad ack {reply:?}"
            );
        }
        muxer.set_ack_reply(None);
        endpoint.connect(HostService::Envd).await.unwrap();
    }

    #[tokio::test]
    async fn slow_acknowledgement_times_out_and_releases_the_permit() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let mut slow = limits(8, 4, 1);
        slow.connect_timeout = Duration::from_millis(300);
        let endpoint = broker(dir.path(), &slow);
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        muxer.set_ack_delay(Duration::from_secs(3));
        let started = Instant::now();
        assert!(endpoint.connect(HostService::Envd).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));

        muxer.set_ack_delay(Duration::ZERO);
        endpoint.connect(HostService::Envd).await.unwrap();
    }

    #[tokio::test]
    async fn snapshot_reset_drops_streams_and_new_connections_work() {
        let _light = HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let endpoint = broker(dir.path(), &limits(8, 4, 4));
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        let mut before = endpoint.connect(HostService::Envd).await.unwrap();
        before.write_all(b"a").await.unwrap();
        before.read_exact(&mut [0u8; 1]).await.unwrap();

        muxer.reset_all();

        let mut buf = [0u8; 1];
        assert!(matches!(before.read(&mut buf).await, Ok(0) | Err(_)));
        let mut after = endpoint.connect(HostService::Envd).await.unwrap();
        after.write_all(b"b").await.unwrap();
        after.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"b");
        // Host listeners survive a reset: the guest can dial again.
        let mut guest = muxer
            .guest_dial(ServicePort::GitMirror.port())
            .await
            .unwrap();
        guest.write_all(b"c").await.unwrap();
        guest.read_exact(&mut buf).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn five_hundred_guest_connections_are_capped_and_shed_observably() {
        let _heavy = HEAVY.write().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = Arc::new(FakeMuxer::new(dir.path()).unwrap());
        // 128 admitted connections cost ~3 descriptors each (accepted stream,
        // client end and the fixture's watcher), keeping the test inside the
        // default `ulimit -n 1024`.
        let endpoint = broker(dir.path(), &limits(768, 136, 192));

        // Eight in flight keeps the backlog race bounded while still driving
        // 600 attempts through the refuse-at-connect state machine.
        let in_flight = Arc::new(Semaphore::new(8));
        let mut dials = Vec::new();
        for _ in 0..600 {
            let muxer = Arc::clone(&muxer);
            let slot = Arc::clone(&in_flight).acquire_owned().await.unwrap();
            dials.push(tokio::spawn(async move {
                let Ok(mut stream) = muxer.guest_dial(ServicePort::GitMirror.port()).await else {
                    // Refused at connect: the service stopped listening.
                    drop(slot);
                    return None;
                };
                // An admitted connection echoes; one still queued when the
                // service stopped listening is closed with the drained backlog.
                if stream.write_all(b"x").await.is_err() {
                    drop(slot);
                    return None;
                }
                let mut byte = [0u8; 1];
                let admitted = matches!(
                    tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte)).await,
                    Ok(Ok(1))
                );
                drop(slot);
                admitted.then_some(stream)
            }));
        }
        let mut admitted = Vec::new();
        for dial in dials {
            if let Some(stream) = dial.await.unwrap() {
                admitted.push(stream);
            }
        }
        let stats = endpoint.stats();

        assert!(
            admitted.len() <= 128,
            "admitted client streams exceeded cap: {stats:?}"
        );
        assert!(
            (127..=128).contains(&stats.guest_accepted),
            "accepted count raced beyond one queued connect: {stats:?}"
        );
        assert_eq!(stats.breaker_trips, 1, "{stats:?}");
        assert_eq!(
            stats.guest_accept_errors, 0,
            "fd exhaustion reached accept: {stats:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn guest_flood_cannot_starve_or_stall_host_initiated_connections() {
        let dir = tempfile::tempdir().unwrap();
        let muxer = Arc::new(FakeMuxer::new(dir.path()).unwrap());
        let _heavy = HEAVY.write().await;
        let limits = limits(64, 64, 192).with_fd_budget(process_budget());
        let endpoint = broker(dir.path(), &limits);
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        // Hostile guest: keep dialing, as many as the device allows, forever.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut flood = Vec::new();
        for _ in 0..16 {
            let (muxer, stop, attempts) =
                (Arc::clone(&muxer), Arc::clone(&stop), Arc::clone(&attempts));
            flood.push(tokio::spawn(async move {
                let mut held = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    let Ok(mut stream) = muxer.guest_dial(ServicePort::GitMirror.port()).await
                    else {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                        continue;
                    };
                    // `guest_dial` succeeded; the broker may still refuse the
                    // queued stream after the breaker closes the listener.
                    // A connection the broker sheds is reset by Firecracker and
                    // frees its device slot; only admitted ones stay held.
                    let admitted = stream.write_all(b"x").await.is_ok()
                        && matches!(
                            tokio::time::timeout(
                                Duration::from_secs(2),
                                stream.read(&mut [0u8; 1])
                            )
                            .await,
                            Ok(Ok(1))
                        );
                    if admitted {
                        held.push(stream);
                        if held.len() > 100 {
                            held.remove(0);
                        }
                    }
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Host-initiated connections keep working at full speed meanwhile.
        let mut worst = Duration::ZERO;
        for round in 0..200u32 {
            let started = Instant::now();
            let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
            stream.write_all(&round.to_be_bytes()).await.unwrap();
            let mut reply = [0u8; 4];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(u32::from_be_bytes(reply), round);
            worst = worst.max(started.elapsed());
        }
        stop.store(true, Ordering::Relaxed);
        for task in flood {
            task.await.unwrap();
        }

        assert!(
            attempts.load(Ordering::Relaxed) > 1000,
            "flood did not run: {} attempts",
            attempts.load(Ordering::Relaxed)
        );
        assert!(
            worst < Duration::from_secs(1),
            "host connect stalled for {worst:?}"
        );
        assert_eq!(endpoint.stats().host_failed, 0);

        // The flood is over and its connections are closed: every permit and
        // device slot returns to baseline.
        wait_for(|| muxer.active_connections() == 0).await;
        wait_for(|| limits.node_guest_permits.available_permits() == 100_000).await;
        let stats = endpoint.stats();
        let shed = stats.guest_shed_sandbox_cap
            + stats.guest_shed_service_cap
            + stats.guest_shed_fd_budget
            + stats.breaker_trips;
        assert!(shed > 0, "caps never engaged: {stats:?}");
        assert_eq!(
            stats.guest_accept_errors, 0,
            "fd exhaustion reached accept: {stats:?}"
        );
        wait_for(|| endpoint.stats().breaker_refusing == 0).await;
        let mut again = muxer
            .guest_dial(ServicePort::GitMirror.port())
            .await
            .unwrap();
        again.write_all(b"y").await.unwrap();
        again.read_exact(&mut [0u8; 1]).await.unwrap();
    }

    #[test]
    fn fd_budget_is_a_percentage_of_the_soft_limit_minus_the_reserve() {
        assert_eq!(FdBudget::from_nofile_limit(1024, 40, 128).total(), 281);
        assert_eq!(FdBudget::from_nofile_limit(512, 40, 128).total(), 76);
        assert_eq!(FdBudget::from_nofile_limit(100, 40, 128).total(), 0);
    }

    /// Several sandboxes flood at once under whatever `ulimit -n` the test runs
    /// with (run it at 512 and 1024): the process budget sheds before the
    /// descriptor table is exhausted, no accept loop ever sees EMFILE, and
    /// host-initiated connects on every sandbox keep working.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn process_fd_budget_sheds_a_multi_sandbox_flood_before_fd_exhaustion() {
        let _heavy = HEAVY.write().await;
        let budget = process_budget();
        let mut sandboxes = Vec::new();
        for _ in 0..4 {
            let dir = tempfile::tempdir().unwrap();
            let muxer = Arc::new(FakeMuxer::new(dir.path()).unwrap());
            let endpoint = broker(
                dir.path(),
                &limits(768, 768, 192).with_fd_budget(budget.clone()),
            );
            spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());
            sandboxes.push((dir, muxer, endpoint));
        }

        let mut flood = Vec::new();
        for (_, muxer, _) in &sandboxes {
            for _ in 0..4 {
                let muxer = Arc::clone(muxer);
                flood.push(tokio::spawn(async move {
                    let mut held = Vec::new();
                    for _ in 0..80 {
                        let Ok(mut stream) = muxer.guest_dial(ServicePort::GitMirror.port()).await
                        else {
                            continue;
                        };
                        let admitted = stream.write_all(b"x").await.is_ok()
                            && matches!(
                                tokio::time::timeout(
                                    Duration::from_secs(2),
                                    stream.read(&mut [0u8; 1])
                                )
                                .await,
                                Ok(Ok(1))
                            );
                        if admitted {
                            held.push(stream);
                        }
                    }
                    held
                }));
            }
        }
        let mut held = Vec::new();
        for task in flood {
            held.extend(task.await.unwrap());
        }

        // Admission never exceeded the budget (two descriptors per connection).
        assert!(
            held.len() * 2 <= budget.total(),
            "{} held vs budget {}",
            held.len(),
            budget.total()
        );
        let shed: u64 = sandboxes
            .iter()
            .map(|(_, _, e)| e.stats().guest_shed_fd_budget)
            .sum();
        let errors: u64 = sandboxes
            .iter()
            .map(|(_, _, e)| e.stats().guest_accept_errors)
            .sum();
        let trips: u64 = sandboxes
            .iter()
            .map(|(_, _, e)| e.stats().breaker_trips)
            .sum();
        assert!(
            shed + trips > 0,
            "the budget never engaged ({} held of {})",
            held.len(),
            budget.total()
        );
        assert_eq!(errors, 0, "a listener hit descriptor exhaustion");

        // With the guest flood still held open, every sandbox's host-initiated
        // connect (the exec/shell path) works.
        for (_, _, endpoint) in &sandboxes {
            let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
            stream.write_all(b"ok").await.unwrap();
            let mut reply = [0u8; 2];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"ok");
        }

        drop(held);
        wait_for(|| budget.available() == budget.total()).await;
    }

    /// The hostile model from Firecracker's source: a guest that never closes
    /// anything. A connection whose host side closed still occupies the 1023-entry
    /// device table for ~2 s, so accept-then-close shedding would let the guest
    /// fill the table at its dial rate. The broker must stop listening instead,
    /// keeping host-initiated connects (exec/shell) fast for the whole flood, and
    /// the table must drain once the guest lets go.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hostile_guest_that_never_closes_cannot_starve_host_connects() {
        let _heavy = HEAVY.write().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = Arc::new(
            FakeMuxer::with_kill_timeout(
                dir.path(),
                1023,
                Duration::from_secs(5),
                Duration::from_secs(2),
            )
            .unwrap(),
        );
        let mut limits = limits(64, 64, 192).with_fd_budget(process_budget());
        limits.refuse_cooldown = Duration::from_millis(2500);
        limits.table_linger = Duration::from_millis(2500);
        let endpoint = broker(dir.path(), &limits);
        spawn_guest_echo(muxer.guest_listen(u32::from(ENVD_PORT)).unwrap());

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut flood = Vec::new();
        for _ in 0..8 {
            let (muxer, stop, attempts) =
                (Arc::clone(&muxer), Arc::clone(&stop), Arc::clone(&attempts));
            flood.push(tokio::spawn(async move {
                let mut never_closed = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    match muxer.guest_dial(ServicePort::GitMirror.port()).await {
                        Ok(stream) => never_closed.push(stream),
                        Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                    }
                }
                never_closed
            }));
        }

        let flood_started = Instant::now();
        let mut latencies = Vec::new();
        let mut peak_table = 0;
        while flood_started.elapsed() < Duration::from_secs(10) {
            let started = Instant::now();
            let mut stream = endpoint
                .connect(HostService::Envd)
                .await
                .expect("host-initiated connect must survive the flood");
            stream.write_all(b"ping").await.unwrap();
            let mut reply = [0u8; 4];
            stream.read_exact(&mut reply).await.unwrap();
            latencies.push(started.elapsed());
            peak_table = peak_table.max(muxer.table_len());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop.store(true, Ordering::Relaxed);
        let mut kept = Vec::new();
        for task in flood {
            kept.extend(task.await.unwrap());
        }

        latencies.sort();
        let p99 = latencies[latencies.len() * 99 / 100];
        let attempts = attempts.load(Ordering::Relaxed);
        let stats = endpoint.stats();
        assert!(
            attempts >= 20_000,
            "flood too slow to be meaningful: {attempts} dials in 10 s"
        );
        assert!(
            stats.breaker_trips >= 1,
            "the service never stopped listening: {stats:?}"
        );
        assert_eq!(stats.host_failed, 0, "{stats:?}");
        assert!(
            p99 < Duration::from_millis(250),
            "host connect p99 {p99:?} over {} samples (table peak {peak_table}, {stats:?})",
            latencies.len()
        );
        assert!(peak_table < 1023, "device table filled: {peak_table}");

        // The guest lets go; Firecracker's kill queue and the broker's linger
        // return the table to baseline within a few seconds.
        drop(kept);
        let drained = Instant::now();
        while muxer.table_len() > 0 {
            assert!(
                drained.elapsed() < Duration::from_secs(5),
                "table still holds {} entries",
                muxer.table_len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        wait_for(|| limits.node_guest_permits.available_permits() == 100_000).await;
        wait_for(|| endpoint.stats().breaker_refusing == 0).await;
        wait_for(|| endpoint.stats().guest_lingering == 0).await;
    }
}
