//! Guest-to-host host-service forwarding.
//!
//! AgentENV's guest relay dials fixed vsock ports for host services: 5000 (git
//! mirror), 5001 (cache proxy), and 5003 (host-services RPC). [`ForwardService`]
//! turns one of those ports into a proxy for a host Unix socket owned by a host
//! service process, optionally supervised by the node integration.
//!
//! Identity is the connection's origin, never a guest claim. For each admitted
//! connection the forwarder writes the preamble
//! `PRELOOP-HOST-SERVICE/1 <sandbox_id>\n` before copying bytes, and the host
//! service resolves the per-sandbox binding from that line. The forwarder dials
//! the configured target itself, so the guest never learns or selects a host
//! path: an unconfigured port is simply not bound, and a dial failure closes
//! the guest connection instead of reaching anything else.
//!
//! Failures are per connection and never take down the broker: the accept loop
//! keeps running (it is a separate task), and a refused or unreachable target
//! only closes the guest side. [`register_forward_services`] installs the
//! handlers named by `[vsock.forward]` in the process registry during server
//! startup, before any sandbox binds its listeners.

use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{copy, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use super::registry::{GuestConnection, VsockService, VsockServices};
use crate::cfg::VsockConfig;
use crate::types::SandboxId;
use crate::vsock_spec::ServicePort;

/// Identity line every forwarded connection starts with.
///
/// Keep this in sync with the host-service ingress parser: the contract caps
/// the preamble at [`MAX_PREAMBLE_BYTES`] including the newline.
pub const PREAMBLE_PREFIX: &str = "PRELOOP-HOST-SERVICE/1";

/// Upper bound a host-service ingress accepts for the preamble line.
pub const MAX_PREAMBLE_BYTES: usize = 256;

/// Forwards one guest-to-host vsock port to a host Unix socket.
///
/// The handler is cheap to clone in registry terms: it holds only the target
/// path and the dial deadline, so the same service can serve every sandbox
/// (each connection carries its own sandbox id and admission permits).
pub struct ForwardService {
    target: PathBuf,
    connect_timeout: Duration,
}

impl ForwardService {
    pub fn new(target: impl Into<PathBuf>, connect_timeout: Duration) -> Self {
        Self {
            target: target.into(),
            connect_timeout,
        }
    }

    /// Host Unix socket this forwarder dials.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Deadline for dialing the target and writing the preamble.
    pub fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    /// The exact identity line written before copying bytes.
    fn preamble(sandbox_id: SandboxId) -> io::Result<Vec<u8>> {
        let line = format!("{PREAMBLE_PREFIX} {sandbox_id}\n");
        if line.len() > MAX_PREAMBLE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "host-service preamble for {sandbox_id} is {} bytes, above the {MAX_PREAMBLE_BYTES}-byte limit",
                    line.len()
                ),
            ));
        }
        Ok(line.into_bytes())
    }

    /// Refuses a target that is a symlink or not a Unix socket.
    ///
    /// Checked on every connection: the target is host state that may have
    /// been replaced since startup, and following a symlink would let whatever
    /// can write the target's directory redirect trusted host traffic.
    fn validate_target(path: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("host-service target {}: {err}", path.display()),
            )
        })?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing symlink at host-service target {}", path.display()),
            ));
        }
        if !file_type.is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "host-service target {} is not a Unix socket",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    /// Validates and dials the target within the configured connect timeout.
    async fn dial(&self, sandbox_id: SandboxId, port: ServicePort) -> io::Result<UnixStream> {
        Self::validate_target(&self.target)?;
        match timeout(self.connect_timeout, UnixStream::connect(&self.target)).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(err)) => Err(io::Error::new(
                err.kind(),
                format!(
                    "connect to host-service target {} for {sandbox_id} ({}): {err}",
                    self.target.display(),
                    port.name()
                ),
            )),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "connect to host-service target {} for {sandbox_id} ({}) exceeded {:?}",
                    self.target.display(),
                    port.name(),
                    self.connect_timeout
                ),
            )),
        }
    }

    async fn write_preamble(&self, upstream: &mut UnixStream, preamble: &[u8]) -> io::Result<()> {
        let write = async {
            upstream.write_all(preamble).await?;
            upstream.flush().await
        };
        match timeout(self.connect_timeout, write).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "host-service preamble write for target {} exceeded {:?}",
                    self.target.display(),
                    self.connect_timeout
                ),
            )),
        }
    }
}

#[async_trait]
impl VsockService for ForwardService {
    async fn serve(&self, connection: GuestConnection) {
        let sandbox_id = connection.sandbox_id;
        let port = connection.port;

        let mut upstream = match self.dial(sandbox_id, port).await {
            Ok(upstream) => upstream,
            Err(err) => {
                let outcome = if err.kind() == io::ErrorKind::InvalidInput {
                    "target_refused"
                } else {
                    "connect_error"
                };
                metrics::counter!(
                    "agentenv_vsock_forward_total",
                    "service" => port.name(),
                    "outcome" => outcome
                )
                .increment(1);
                debug!(
                    sandbox_id = %sandbox_id,
                    service = port.name(),
                    target = %self.target.display(),
                    error = %err,
                    "vsock forward refused a guest connection"
                );
                return;
            }
        };

        let preamble = match Self::preamble(sandbox_id) {
            Ok(preamble) => preamble,
            Err(err) => {
                metrics::counter!(
                    "agentenv_vsock_forward_total",
                    "service" => port.name(),
                    "outcome" => "invalid_preamble"
                )
                .increment(1);
                debug!(
                    sandbox_id = %sandbox_id,
                    service = port.name(),
                    error = %err,
                    "vsock forward refused a guest connection with an invalid preamble"
                );
                return;
            }
        };

        if let Err(err) = self.write_preamble(&mut upstream, &preamble).await {
            metrics::counter!(
                "agentenv_vsock_forward_total",
                "service" => port.name(),
                "outcome" => "connect_error"
            )
            .increment(1);
            debug!(
                sandbox_id = %sandbox_id,
                service = port.name(),
                target = %self.target.display(),
                error = %err,
                "vsock forward failed to write the host-service preamble"
            );
            return;
        }

        metrics::counter!(
            "agentenv_vsock_forward_total",
            "service" => port.name(),
            "outcome" => "accepted"
        )
        .increment(1);
        let (direction, copied) = relay(connection, upstream).await;
        match copied {
            Ok(bytes) => debug!(
                sandbox_id = %sandbox_id,
                service = port.name(),
                direction = direction.name(),
                bytes,
                "vsock forwarded connection closed"
            ),
            Err(err) => debug!(
                sandbox_id = %sandbox_id,
                service = port.name(),
                direction = direction.name(),
                error = %err,
                "vsock forwarded connection ended with an error"
            ),
        }
    }
}

/// Which side ended the forwarding loop first.
///
/// Firecracker does not preserve AF_VSOCK half-close, so the relay treats the
/// first observed close as the end of the session and drops both streams
/// instead of waiting for the peer. Protocols that need
/// request → `shutdown(SHUT_WR)` → response are not supported over this
/// transport (see `docs/src/internals/vsock.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    GuestToHost,
    HostToGuest,
}

impl Direction {
    const fn name(self) -> &'static str {
        match self {
            Direction::GuestToHost => "guest_to_host",
            Direction::HostToGuest => "host_to_guest",
        }
    }
}

/// Copies full-duplex until either side closes.
///
/// Both copies own one direction of the pair, so a slow or half-dead peer
/// cannot wedge the other direction, and dropping the losing future closes the
/// guest stream and the host socket together.
async fn relay(connection: GuestConnection, upstream: UnixStream) -> (Direction, io::Result<u64>) {
    let (mut guest_read, mut guest_write) = tokio::io::split(connection);
    let (mut host_read, mut host_write) = upstream.into_split();
    tokio::select! {
        result = copy(&mut guest_read, &mut host_write) => (Direction::GuestToHost, result),
        result = copy(&mut host_read, &mut guest_write) => (Direction::HostToGuest, result),
    }
}

/// `[vsock.forward]` entries paired with the guest relay port they serve.
fn configured_targets(config: &VsockConfig) -> [(ServicePort, Option<&Path>); 3] {
    [
        (ServicePort::GitMirror, config.forward.git.as_deref()),
        (ServicePort::CacheProxy, config.forward.cache.as_deref()),
        (
            ServicePort::HostServices,
            config.forward.services.as_deref(),
        ),
    ]
}

/// Registers a [`ForwardService`] for every configured `[vsock.forward]` entry.
///
/// Must run before sandboxes start: the broker binds one listener per
/// registered port when a sandbox boots, so a handler registered later is not
/// reachable for an already-running sandbox. Returns the ports registered.
pub fn register_forward_services(config: &VsockConfig) -> Vec<ServicePort> {
    let targets = configured_targets(config);
    let configured = targets
        .iter()
        .filter(|(_, target)| target.is_some())
        .count();
    if configured == 0 {
        return Vec::new();
    }
    if !config.enabled {
        warn!(
            services = configured,
            "[vsock.forward] is configured but vsock.enabled = false; host-service forwarding stays off"
        );
        return Vec::new();
    }
    let connect_timeout = Duration::from_millis(config.connect_timeout_ms);
    let mut registered = Vec::with_capacity(configured);
    for (port, target) in targets {
        let Some(target) = target else {
            continue;
        };
        VsockServices::global()
            .register(port, Arc::new(ForwardService::new(target, connect_timeout)));
        info!(
            service = port.name(),
            target = %target.display(),
            "registered vsock host-service forwarder"
        );
        registered.push(port);
    }
    registered
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::*;
    use crate::cfg::ConfigManager;
    use crate::sandbox::vsock::fixture::FakeMuxer;
    use crate::sandbox::vsock::{VsockEndpoint, VsockLimits, FD_HEAVY};

    const CACHE_PORT: u32 = ServicePort::CacheProxy.port();
    const ENVD_PORT: u16 = 49983;
    const TEST_TIMEOUT: Duration = Duration::from_secs(2);

    fn limits() -> VsockLimits {
        VsockLimits::from_config(&ConfigManager::global_config().vsock)
    }

    fn start_endpoint(dir: &Path, sandbox_id: SandboxId, target: &Path) -> VsockEndpoint {
        let services = VsockServices::new();
        services.register(
            ServicePort::CacheProxy,
            Arc::new(ForwardService::new(target, Duration::from_millis(500))),
        );
        VsockEndpoint::bind(sandbox_id, dir, ENVD_PORT, &limits(), &services)
            .expect("bind test vsock endpoint")
    }

    /// Reads the preamble line the forwarder wrote to the host service.
    async fn read_preamble(stream: &mut UnixStream) -> Vec<u8> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0_u8; 1];
            timeout(TEST_TIMEOUT, stream.read_exact(&mut byte))
                .await
                .expect("host-service preamble read timed out")
                .expect("host-service preamble read failed");
            line.push(byte[0]);
            if byte[0] == b'\n' {
                return line;
            }
        }
    }

    /// A forwarding failure must close the guest side promptly, without a
    /// panic or a stuck handler.
    async fn expect_guest_closed(guest: &mut crate::sandbox::vsock::fixture::GuestStream) {
        let mut buf = [0_u8; 1];
        let read = timeout(TEST_TIMEOUT, guest.read(&mut buf))
            .await
            .expect("forwarding failure must close the guest connection");
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "guest read after a forwarding failure: {read:?}"
        );
    }

    #[test]
    fn forward_config_maps_entries_to_their_relay_ports() {
        let mut config = crate::cfg::AppConfig::default().vsock;
        config.forward.git = Some(PathBuf::from("/run/preloop/host/git.sock"));
        config.forward.cache = Some(PathBuf::from("/run/preloop/host/cache.sock"));
        config.forward.services = Some(PathBuf::from("/run/preloop/host/services.sock"));

        let targets = configured_targets(&config);
        assert_eq!(
            targets[0],
            (
                ServicePort::GitMirror,
                Some(Path::new("/run/preloop/host/git.sock"))
            )
        );
        assert_eq!(
            targets[1],
            (
                ServicePort::CacheProxy,
                Some(Path::new("/run/preloop/host/cache.sock"))
            )
        );
        assert_eq!(
            targets[2],
            (
                ServicePort::HostServices,
                Some(Path::new("/run/preloop/host/services.sock"))
            )
        );

        config.forward.cache = None;
        assert_eq!(
            configured_targets(&config)[1],
            (ServicePort::CacheProxy, None)
        );
    }

    #[tokio::test]
    async fn guest_dial_forwards_the_preamble_and_streams_both_ways() {
        let _light = FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let target = dir.path().join("cache.sock");
        let listener = UnixListener::bind(&target).unwrap();
        let sandbox_id = SandboxId::new();
        let endpoint = start_endpoint(dir.path(), sandbox_id, &target);

        let host = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let preamble = read_preamble(&mut stream).await;
            let mut request = [0_u8; 4];
            stream.read_exact(&mut request).await.unwrap();
            stream.write_all(&request).await.unwrap();
            preamble
        });

        let mut guest = muxer.guest_dial(CACHE_PORT).await.unwrap();
        guest.write_all(b"ping").await.unwrap();
        let mut reply = [0_u8; 4];
        guest.read_exact(&mut reply).await.unwrap();

        assert_eq!(&reply, b"ping");
        assert_eq!(
            host.await.unwrap(),
            format!("{PREAMBLE_PREFIX} {sandbox_id}\n").into_bytes()
        );
        drop(endpoint);
    }

    #[tokio::test]
    async fn unconfigured_ports_stay_unbound() {
        let _light = FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let target = dir.path().join("cache.sock");
        let listener = UnixListener::bind(&target).unwrap();
        // Only the cache port has a target in this endpoint's registry.
        let _endpoint = start_endpoint(dir.path(), SandboxId::new(), &target);

        assert!(
            muxer
                .guest_dial(ServicePort::GitMirror.port())
                .await
                .is_err(),
            "a port without a [vsock.forward] target must not be bound"
        );
        assert!(timeout(Duration::from_millis(200), listener.accept())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn missing_target_closes_the_guest_connection() {
        let _light = FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let target = dir.path().join("absent.sock");
        let _endpoint = start_endpoint(dir.path(), SandboxId::new(), &target);

        let mut guest = muxer.guest_dial(CACHE_PORT).await.unwrap();
        expect_guest_closed(&mut guest).await;
    }

    #[tokio::test]
    async fn non_socket_target_is_refused_and_closes_the_guest_connection() {
        let _light = FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let target = dir.path().join("cache.sock");
        std::fs::write(&target, b"not a socket").unwrap();
        let _endpoint = start_endpoint(dir.path(), SandboxId::new(), &target);

        let mut guest = muxer.guest_dial(CACHE_PORT).await.unwrap();
        expect_guest_closed(&mut guest).await;
        assert_eq!(std::fs::read(&target).unwrap(), b"not a socket");
    }

    #[tokio::test]
    async fn symlink_target_is_refused_without_dialing_it() {
        let _light = FD_HEAVY.read().await;
        let dir = tempfile::tempdir().unwrap();
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let live = dir.path().join("live.sock");
        let listener = UnixListener::bind(&live).unwrap();
        let target = dir.path().join("cache.sock");
        std::os::unix::fs::symlink(&live, &target).unwrap();
        let _endpoint = start_endpoint(dir.path(), SandboxId::new(), &target);

        let mut guest = muxer.guest_dial(CACHE_PORT).await.unwrap();
        expect_guest_closed(&mut guest).await;

        assert!(
            timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err(),
            "the forwarder dialed through a symlink"
        );
        assert!(std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[tokio::test]
    async fn two_sandboxes_forward_their_own_ids() {
        let _light = FD_HEAVY.read().await;
        let service_dir = tempfile::tempdir().unwrap();
        let target = service_dir.path().join("cache.sock");
        let listener = UnixListener::bind(&target).unwrap();
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let muxer_a = FakeMuxer::new(dir_a.path()).unwrap();
        let muxer_b = FakeMuxer::new(dir_b.path()).unwrap();
        let id_a = SandboxId::new();
        let id_b = SandboxId::new();
        let _endpoint_a = start_endpoint(dir_a.path(), id_a, &target);
        let _endpoint_b = start_endpoint(dir_b.path(), id_b, &target);

        let _guest_a = muxer_a.guest_dial(CACHE_PORT).await.unwrap();
        let _guest_b = muxer_b.guest_dial(CACHE_PORT).await.unwrap();

        let mut preambles = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = timeout(TEST_TIMEOUT, listener.accept())
                .await
                .expect("host-service accept timed out")
                .unwrap();
            preambles.push(read_preamble(&mut stream).await);
        }

        let expected_a = format!("{PREAMBLE_PREFIX} {id_a}\n").into_bytes();
        let expected_b = format!("{PREAMBLE_PREFIX} {id_b}\n").into_bytes();
        assert_ne!(expected_a, expected_b);
        assert!(
            preambles.contains(&expected_a),
            "missing preamble for {id_a}: {preambles:?}"
        );
        assert!(
            preambles.contains(&expected_b),
            "missing preamble for {id_b}: {preambles:?}"
        );
    }
}
