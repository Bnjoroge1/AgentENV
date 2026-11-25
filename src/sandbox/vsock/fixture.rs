//! In-process emulation of Firecracker's virtio-vsock host muxer.
//!
//! The fixture is used by unit tests (through `super::uds::tests`) and by
//! integration tests (included with `#[path = "../src/sandbox/vsock/fixture.rs"]`),
//! so it must only depend on `std` and `tokio`.
//!
//! Behaviour mirrored from Firecracker:
//!
//! * the device socket is `<dir>/vsock.sock`;
//! * a host connection starts with `CONNECT <guest-port>\n` (at most 32 bytes
//!   including the newline) and receives `OK <host-port>\n` only after the
//!   guest accepts, where `host-port` lies in `[2^30, 2^31)`;
//! * guest-initiated connections to port `N` appear at `<dir>/vsock.sock_N`;
//! * at most 1023 connections exist at once, across both directions; the next
//!   connection is closed instead of being established;
//! * snapshot creation resets every live connection while guest listeners
//!   survive (`reset_all`).
#![allow(dead_code)] // The fixture API is intentionally wider than any one test.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    os::unix::{
        io::AsRawFd,
        net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream},
    },
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    task::{Context, Poll},
    thread,
    time::{Duration, Instant},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener as TokioUnixListener, UnixStream as TokioUnixStream};

/// Firecracker's per-device connection limit (both directions, all ports).
pub const FIRECRACKER_MAX_CONNECTIONS: usize = 1023;

/// Guest ports at or above this value are reserved by Firecracker. Kept in
/// sync with `uds::VSOCK_PORT_LIMIT`.
pub const GUEST_PORT_LIMIT: u32 = 1 << 30;

const MAX_CONNECT_BYTES: usize = 32;
const HOST_PORT_BASE: u32 = 1 << 30;
const HOST_PORT_END: u32 = 1 << 31;

/// Path Firecracker dials for a guest-initiated connection to `port`.
/// Mirrors `uds::service_socket_path`; keep the two in sync.
pub fn service_path(vsock_uds: &Path, port: u32) -> PathBuf {
    let mut path = vsock_uds.as_os_str().to_os_string();
    path.push(format!("_{port}"));
    PathBuf::from(path)
}

struct Shared {
    root: PathBuf,
    uds: PathBuf,
    max_conns: usize,
    handshake_timeout: Duration,
    kill_timeout: Duration,
    active: AtomicUsize,
    next_id: AtomicU64,
    next_host_port: AtomicU32,
    stop: AtomicBool,
    guest_listeners: Mutex<HashMap<u32, PathBuf>>,
    live: Mutex<HashMap<u64, LiveConnection>>,
    ack_reply: Mutex<Option<Vec<u8>>>,
    ack_delay: Mutex<Duration>,
}

/// One live device-table entry: the streams to shut down on reset and the
/// slot it occupies. Tracking the slot lets `reset_all` free the table without
/// waiting for the owning `GuestStream` (or its peer watcher) to be dropped.
struct LiveConnection {
    streams: Vec<StdUnixStream>,
    slot: Arc<ConnectionSlot>,
}

/// A fake Firecracker vsock device.
pub struct FakeMuxer {
    shared: Arc<Shared>,
    accept_thread: Option<thread::JoinHandle<()>>,
    // Writing a byte (or dropping the handle) wakes the non-blocking accept
    // loop; it never depends on the device socket path or its backlog.
    wake: Option<StdUnixStream>,
}

impl FakeMuxer {
    /// Starts a muxer bound at `<dir>/vsock.sock` with Firecracker's default
    /// connection limit and a 5 second CONNECT handshake timeout.
    pub fn new(dir: &Path) -> io::Result<Self> {
        Self::with_limits(dir, FIRECRACKER_MAX_CONNECTIONS, Duration::from_secs(5))
    }

    /// Starts a muxer with test-friendly limits.
    pub fn with_limits(
        dir: &Path,
        max_conns: usize,
        handshake_timeout: Duration,
    ) -> io::Result<Self> {
        Self::with_kill_timeout(
            dir,
            max_conns,
            handshake_timeout,
            Duration::from_millis(2000),
        )
    }

    /// Starts a muxer with explicit handshake and kill timeouts. Firecracker
    /// keeps a connection after the host side closes for
    /// CONN_SHUTDOWN_TIMEOUT (2000 ms) before killing it; `Duration::MAX`
    /// models a peer that is never killed until the caller drops it.
    pub fn with_kill_timeout(
        dir: &Path,
        max_conns: usize,
        handshake_timeout: Duration,
        kill_timeout: Duration,
    ) -> io::Result<Self> {
        if max_conns == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "connection limit must be positive",
            ));
        }
        fs::create_dir_all(dir)?;
        let uds = dir.join("vsock.sock");
        match fs::remove_file(&uds) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = StdUnixListener::bind(&uds)?;
        // Non-blocking accept plus a socketpair wake: Drop must never block on
        // a full accept queue or on a path that a test already unlinked.
        listener.set_nonblocking(true)?;
        let (wake_reader, wake_writer) = StdUnixStream::pair()?;
        wake_reader.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            root: dir.to_path_buf(),
            uds,
            max_conns,
            handshake_timeout,
            kill_timeout,
            active: AtomicUsize::new(0),
            next_id: AtomicU64::new(0),
            next_host_port: AtomicU32::new(HOST_PORT_BASE),
            stop: AtomicBool::new(false),
            guest_listeners: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            ack_reply: Mutex::new(None),
            ack_delay: Mutex::new(Duration::ZERO),
        });
        let accept_shared = Arc::clone(&shared);
        let accept_thread =
            thread::spawn(move || accept_loop(listener, wake_reader, accept_shared));
        Ok(Self {
            shared,
            accept_thread: Some(accept_thread),
            wake: Some(wake_writer),
        })
    }

    /// Device socket path (`<dir>/vsock.sock`).
    pub fn uds_path(&self) -> PathBuf {
        self.shared.uds.clone()
    }

    /// Root directory passed to the constructor.
    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    /// Registers a guest-side listener. Incoming host `CONNECT` requests for
    /// `port` are dialled into this listener after it is accepted.
    pub fn guest_listen(&self, port: u32) -> io::Result<GuestListener> {
        validate_port(port)?;
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let path = self.shared.root.join(format!(".guest-{port}-{id}.sock"));
        let _ = fs::remove_file(&path);
        let listener = StdUnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        self.shared
            .guest_listeners
            .lock()
            .expect("fixture mutex poisoned")
            .insert(port, path.clone());
        Ok(GuestListener {
            shared: Arc::clone(&self.shared),
            port,
            path,
            listener: TokioUnixListener::from_std(listener)?,
        })
    }

    /// Emulates a guest connecting to CID 2 port `port`. The returned stream
    /// is the guest end of the connection; the peer is whatever listens at
    /// `<dir>/vsock.sock_<port>`.
    pub async fn guest_dial(&self, port: u32) -> io::Result<GuestStream> {
        validate_port(port)?;
        // Reserve, but a failed connect releases the slot immediately and
        // leaves no table entry: Firecracker sends an RST and inserts nothing.
        let slot = ConnectionSlot::acquire(&self.shared)?;
        let path = service_path(&self.shared.uds, port);
        let stream = TokioUnixStream::connect(&path).await?;
        let std_stream = stream.into_std()?;
        let monitor = std_stream.try_clone()?;
        let watch = std_stream.try_clone()?;
        let inner = TokioUnixStream::from_std(std_stream)?;
        let gone = Arc::new(AtomicBool::new(false));
        if self.shared.kill_timeout != Duration::MAX {
            let watcher_slot = Arc::clone(&slot);
            let watcher_gone = Arc::clone(&gone);
            let kill_timeout = self.shared.kill_timeout;
            thread::spawn(move || {
                watch_guest_peer(watch, watcher_slot, watcher_gone, kill_timeout)
            });
        }
        let live_id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        self.shared
            .live
            .lock()
            .expect("fixture mutex poisoned")
            .insert(
                live_id,
                LiveConnection {
                    streams: vec![monitor],
                    slot: Arc::clone(&slot),
                },
            );
        Ok(GuestStream {
            inner,
            shared: Arc::clone(&self.shared),
            live_id,
            slot,
            gone,
        })
    }

    /// Emulates Firecracker's snapshot `TRANSPORT_RESET`: every live stream is
    /// shut down, every device-table slot is released immediately (guest
    /// streams may hold their fd well past the reset), and registered guest
    /// listeners keep accepting.
    pub fn reset_all(&self) {
        let live = std::mem::take(&mut *self.shared.live.lock().expect("fixture mutex poisoned"));
        for connection in live.values() {
            // Release before shutting the streams down: a reset frees the
            // table at once, so a guest reconnecting right after it must not
            // be refused by slots owned by the previous connections.
            connection.slot.release();
            for stream in &connection.streams {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    /// Overrides the `OK <host-port>\n` reply for subsequent host-initiated
    /// connections. Used to inject garbage or an oversized acknowledgement.
    pub fn set_ack_reply(&self, reply: Option<Vec<u8>>) {
        *self
            .shared
            .ack_reply
            .lock()
            .expect("fixture mutex poisoned") = reply;
    }

    /// Delays the acknowledgement for subsequent host-initiated connections.
    pub fn set_ack_delay(&self, delay: Duration) {
        *self
            .shared
            .ack_delay
            .lock()
            .expect("fixture mutex poisoned") = delay;
    }

    /// Number of connections currently counted against the device limit,
    /// including entries lingering after the host side closed.
    pub fn active_connections(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Alias for `active_connections`, matching Firecracker's `conn_map.len()`.
    pub fn table_len(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }
}

impl Drop for FakeMuxer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop through the socketpair; connecting to the
        // device path could block on a full backlog or fail if the test
        // already unlinked it.
        if let Some(mut wake) = self.wake.take() {
            let _ = wake.write_all(b"x");
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        self.reset_all();
        let _ = fs::remove_file(&self.shared.uds);
    }
}

/// A registered guest-side listener (the guest end of host-initiated conns).
pub struct GuestListener {
    shared: Arc<Shared>,
    port: u32,
    path: PathBuf,
    listener: TokioUnixListener,
}

impl GuestListener {
    /// Accepts the next host-initiated connection.
    pub async fn accept(&self) -> io::Result<TokioUnixStream> {
        let (stream, _) = self.listener.accept().await?;
        Ok(stream)
    }

    pub fn port(&self) -> u32 {
        self.port
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for GuestListener {
    fn drop(&mut self) {
        let mut listeners = self
            .shared
            .guest_listeners
            .lock()
            .expect("fixture mutex poisoned");
        if listeners.get(&self.port) == Some(&self.path) {
            listeners.remove(&self.port);
        }
        drop(listeners);
        let _ = fs::remove_file(&self.path);
    }
}

/// Guest end of a guest-initiated connection. Counts against the device
/// connection limit until dropped.
pub struct GuestStream {
    inner: TokioUnixStream,
    shared: Arc<Shared>,
    live_id: u64,
    slot: Arc<ConnectionSlot>,
    gone: Arc<AtomicBool>,
}

impl GuestStream {
    /// Borrows the underlying stream.
    pub fn get_ref(&self) -> &TokioUnixStream {
        &self.inner
    }
}

impl std::fmt::Debug for GuestStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GuestStream")
    }
}

impl Drop for GuestStream {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::SeqCst);
        self.slot.release();
        self.shared
            .live
            .lock()
            .expect("fixture mutex poisoned")
            .remove(&self.live_id);
    }
}

impl AsyncRead for GuestStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for GuestStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct ConnectionSlot {
    shared: Arc<Shared>,
    released: AtomicBool,
}

impl ConnectionSlot {
    fn acquire(shared: &Arc<Shared>) -> io::Result<Arc<Self>> {
        let count = shared.active.fetch_add(1, Ordering::SeqCst);
        if count >= shared.max_conns {
            shared.active.fetch_sub(1, Ordering::SeqCst);
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "Firecracker vsock connection limit reached",
            ));
        }
        Ok(Arc::new(Self {
            shared: Arc::clone(shared),
            released: AtomicBool::new(false),
        }))
    }

    fn release(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            self.shared.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.release();
    }
}

// Watches a guest-initiated connection for the host peer closing. Firecracker
// keeps the device entry for CONN_SHUTDOWN_TIMEOUT after that close even if
// the guest never closes its fd; the slot is released at expiry (or sooner if
// the GuestStream is dropped).
fn watch_guest_peer(
    watch: StdUnixStream,
    slot: Arc<ConnectionSlot>,
    gone: Arc<AtomicBool>,
    kill_timeout: Duration,
) {
    let fd = watch.as_raw_fd();
    loop {
        if gone.load(Ordering::SeqCst) {
            return;
        }
        let mut poll_fd = libc::pollfd {
            fd,
            events: (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) as libc::c_short,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 50) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if ready == 0 {
            continue;
        }
        if poll_fd.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
            break;
        }
    }
    let deadline = Instant::now() + kill_timeout;
    while Instant::now() < deadline {
        if gone.load(Ordering::SeqCst) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(Duration::from_millis(10).min(remaining));
    }
    if gone.load(Ordering::SeqCst) {
        return;
    }
    let _ = watch.shutdown(std::net::Shutdown::Both);
    slot.release();
}

fn accept_loop(listener: StdUnixListener, mut wake: StdUnixStream, shared: Arc<Shared>) {
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        // A byte or EOF on the wake socket means Drop is joining us.
        let mut wake_byte = [0_u8; 1];
        match wake.read(&mut wake_byte) {
            Ok(0) | Ok(_) => return,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
        let stream = match listener.accept() {
            Ok((accepted, _)) => accepted,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) if shared.stop.load(Ordering::SeqCst) => return,
            Err(_) => continue,
        };
        // Accepted streams must stay blocking for the relay threads.
        let _ = stream.set_nonblocking(false);
        if shared.stop.load(Ordering::SeqCst) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        let slot = match ConnectionSlot::acquire(&shared) {
            Ok(slot) => slot,
            Err(_) => {
                // Excess connections are dropped without a handshake,
                // matching a device that has exhausted its connection table.
                let _ = stream.shutdown(std::net::Shutdown::Both);
                continue;
            }
        };
        let connection_shared = Arc::clone(&shared);
        thread::spawn(move || handle_host_connection(stream, &connection_shared, slot));
    }
}

fn handle_host_connection(
    mut host: StdUnixStream,
    shared: &Arc<Shared>,
    slot: Arc<ConnectionSlot>,
) {
    let _ = host.set_read_timeout(Some(shared.handshake_timeout));
    let port = match read_connect_request(&mut host) {
        Ok(port) => port,
        Err(_) => return,
    };
    let guest_path = shared
        .guest_listeners
        .lock()
        .expect("fixture mutex poisoned")
        .get(&port)
        .cloned();
    let Some(guest_path) = guest_path else {
        // Firecracker closes the host connection when nothing listens.
        return;
    };
    let delay = *shared.ack_delay.lock().expect("fixture mutex poisoned");
    if !delay.is_zero() {
        thread::sleep(delay);
    }
    let guest = match StdUnixStream::connect(&guest_path) {
        Ok(guest) => guest,
        Err(_) => return,
    };
    let reply = shared
        .ack_reply
        .lock()
        .expect("fixture mutex poisoned")
        .clone()
        .unwrap_or_else(|| format!("OK {}\n", next_host_port(shared)).into_bytes());
    if host.write_all(&reply).is_err() {
        return;
    }
    let _ = host.set_read_timeout(None);

    let live_id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    let monitors = host
        .try_clone()
        .and_then(|host_clone| Ok(vec![host_clone, guest.try_clone()?]));
    if let Ok(monitors) = monitors {
        shared.live.lock().expect("fixture mutex poisoned").insert(
            live_id,
            LiveConnection {
                streams: monitors,
                slot: Arc::clone(&slot),
            },
        );
    }
    relay_pair(host, guest, shared.kill_timeout);
    shared
        .live
        .lock()
        .expect("fixture mutex poisoned")
        .remove(&live_id);
}

fn read_connect_request(stream: &mut StdUnixStream) -> io::Result<u32> {
    let mut line = Vec::with_capacity(MAX_CONNECT_BYTES);
    let mut byte = [0_u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "host closed before sending CONNECT",
                ));
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
                if line.len() + 1 > MAX_CONNECT_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "CONNECT request exceeds 32 bytes",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let line = std::str::from_utf8(&line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CONNECT is not UTF-8"))?;
    let port = line
        .strip_prefix("CONNECT ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing CONNECT prefix"))?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CONNECT port is not numeric",
        ));
    }
    let port: u32 = port
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CONNECT port overflows u32"))?;
    validate_port(port)?;
    Ok(port)
}

fn validate_port(port: u32) -> io::Result<()> {
    if port == 0 || port >= GUEST_PORT_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("guest port {port} is outside the usable range"),
        ));
    }
    Ok(())
}

/// Firecracker allocates host ports from the top half of the u32 space.
fn next_host_port(shared: &Shared) -> u32 {
    loop {
        let current = shared.next_host_port.load(Ordering::Relaxed);
        let next = if current + 1 >= HOST_PORT_END {
            HOST_PORT_BASE
        } else {
            current + 1
        };
        if shared
            .next_host_port
            .compare_exchange(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return current;
        }
    }
}

fn relay_pair(host: StdUnixStream, guest: StdUnixStream, kill_timeout: Duration) {
    let (host_reader, guest_writer) = match (host.try_clone(), guest.try_clone()) {
        (Ok(host_reader), Ok(guest_writer)) => (host_reader, guest_writer),
        _ => return,
    };
    let (host_eof_tx, host_eof_rx) = mpsc::channel();
    let forward = thread::spawn(move || {
        copy_half(host_reader, guest_writer);
        let _ = host_eof_tx.send(());
    });
    if kill_timeout != Duration::MAX {
        let guest_watch = guest.try_clone();
        let host_watch = host.try_clone();
        thread::spawn(move || {
            if host_eof_rx.recv().is_err() {
                return;
            }
            // Firecracker keeps a host-closed connection for
            // CONN_SHUTDOWN_TIMEOUT waiting for the guest to tear it down.
            thread::sleep(kill_timeout);
            if let Ok(watch) = guest_watch {
                let _ = watch.shutdown(std::net::Shutdown::Both);
            }
            if let Ok(watch) = host_watch {
                let _ = watch.shutdown(std::net::Shutdown::Both);
            }
        });
    }
    copy_half(guest, host);
    let _ = forward.join();
}

fn copy_half(mut from: StdUnixStream, mut to: StdUnixStream) {
    let mut buf = [0_u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                if to.write_all(&buf[..read]).is_err() {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Write);
}
