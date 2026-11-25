//! Firecracker virtio-vsock host-side Unix socket helpers.
//!
//! Firecracker exposes one vsock device per VM through a single host Unix
//! socket (`<work_dir>/vsock.sock`), multiplexing every connection over it:
//!
//! * host -> guest: the host connects to the device socket and writes
//!   `CONNECT <guest-port>\n`. Firecracker answers `OK <host-port>\n` once the
//!   guest accepted, and the socket becomes a raw byte stream. If nothing
//!   listens in the guest, Firecracker closes the host connection.
//! * guest -> host: the guest connects to CID 2 port `N` and Firecracker dials
//!   `<work_dir>/vsock.sock_N`. Without a listener the guest observes a reset.
//!
//! The device allows at most 1023 concurrent connections (both directions,
//! all ports). Limits are enforced here and by callers, never by trusting the
//! guest. Guest ports at or above `2^30` are reserved for Firecracker's own
//! host-side port allocation and are rejected.
//!
//! Handshake parsing is deliberately strict and reads the acknowledgement one
//! byte at a time: guest bytes that arrive in the same segment as the `OK`
//! line must remain queued for the caller. Nothing here buffers ahead.
#![allow(dead_code)] // Consumed by the broker module on the merged branch.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use tokio::net::UnixListener;

/// Guest ports at or above this value are reserved for Firecracker's
/// host-side port namespace and must never be requested by the host.
pub(crate) const VSOCK_PORT_LIMIT: u32 = 1 << 30;

/// Maximum length of a Unix socket path in `sun_path`, excluding the NUL.
const MAX_SUN_PATH: usize = 107;

/// Accept-queue depth for guest-initiated service listeners.
pub(crate) const VSOCK_SERVICE_BACKLOG: i32 = 8;

/// Upper bound for the `OK <host-port>\n` acknowledgement.
const MAX_ACK_BYTES: usize = 64;

/// Path of the per-port socket Firecracker dials for guest-initiated
/// connections. Firecracker appends `_<port>` to the configured device path,
/// so this appends to the `OsStr` instead of treating the path as a directory.
pub(crate) fn service_socket_path(vsock_uds: &Path, port: u32) -> PathBuf {
    let mut path = vsock_uds.as_os_str().to_os_string();
    path.push(format!("_{port}"));
    PathBuf::from(path)
}

/// Binds the host listener for a guest-initiated connection port.
///
/// The listener is published at its final path with mode 0600 and only after
/// the socket exists under a private temporary name, so the final name is
/// never observable with a wider mode. A stale socket left behind by a dead
/// broker is replaced; a live socket, a symlink, or any other file type is
/// never removed. Serialising on a per-port lock file keeps concurrent
/// binders in this process or a sibling process from stealing each other's
/// socket. The lock is advisory: a process that does not call this helper can
/// still bind between the liveness probe and the unlink, so the parent
/// directory must be writable only by the broker's user (the per-VM work
/// directory is).
pub(crate) fn bind_service(vsock_uds: &Path, port: u32) -> io::Result<UnixListener> {
    bind_service_with_backlog(vsock_uds, port, VSOCK_SERVICE_BACKLOG)
}

/// Binds the host listener with an explicit accept-queue depth.
///
/// Firecracker dials these listeners from its single VMM thread, so a deep
/// queue is never needed and a shallow one bounds the damage of a stalled
/// broker. The contract is 0..=8; larger values are rejected.
pub(crate) fn bind_service_with_backlog(
    vsock_uds: &Path,
    port: u32,
    backlog: i32,
) -> io::Result<UnixListener> {
    if !(0..=VSOCK_SERVICE_BACKLOG).contains(&backlog) {
        return Err(invalid_input(format!(
            "vsock service backlog {backlog} is outside 0..={VSOCK_SERVICE_BACKLOG}"
        )));
    }
    validate_guest_port(port)?;
    let path = service_socket_path(vsock_uds, port);
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() > MAX_SUN_PATH {
        return Err(invalid_input(format!(
            "vsock service socket path is {} bytes, above the {MAX_SUN_PATH}-byte sun_path limit",
            bytes.len()
        )));
    }
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("vsock socket directory {} does not exist", parent.display()),
        ));
    }

    // Hold the lock only while inspecting and publishing the path.
    let _lock = lock_port(parent, port)?;
    remove_stale_socket(&path)?;
    let listener = bind_private_then_publish(&path, parent, backlog)?;
    listener.set_nonblocking(true)?;
    UnixListener::from_std(listener)
}

/// Creates, binds, and listens on a Unix socket with an explicit backlog.
/// The std listener owns the fd and closes it on any failure.
fn bind_unix_listener(path: &Path, backlog: i32) -> io::Result<std::os::unix::net::UnixListener> {
    let (addr, addr_len) = unix_sockaddr(path)?;
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh socket; ownership moves into `listener`.
    let listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(fd) };
    let rc = unsafe {
        libc::bind(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            addr_len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let rc = unsafe { libc::listen(fd, backlog) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(listener)
}

/// Opens the per-port lock file and takes an exclusive advisory lock.
fn lock_port(dir: &Path, port: u32) -> io::Result<File> {
    let lock_path = dir.join(format!(".aenv-vsock-{port}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        // A planted symlink must not redirect the open to another file.
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .truncate(false)
        .open(&lock_path)?;
    // SAFETY: `file` owns a valid descriptor for the duration of the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// Removes `path` only when it is a socket that nobody is listening on.
fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if metadata.file_type().is_symlink() {
        return Err(invalid_input(format!(
            "refusing to replace symlink at vsock service socket {}",
            path.display()
        )));
    }
    if !metadata.file_type().is_socket() {
        return Err(invalid_input(format!(
            "refusing to replace non-socket at vsock service socket {}",
            path.display()
        )));
    }
    if socket_is_live(path)? {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("vsock service socket {} is live", path.display()),
        ));
    }
    fs::remove_file(path)
}

/// Probes a Unix socket without blocking. `EAGAIN` means the listener exists
/// but its backlog is full, which still counts as live.
fn socket_is_live(path: &Path) -> io::Result<bool> {
    let (addr, addr_len) = unix_sockaddr(path)?;
    // Non-blocking on purpose: a live listener whose accept queue is full
    // reports EAGAIN, which still means live. A blocking connect would stall
    // bind_service (and its per-port lock) for as long as the kernel allows.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh socket owned by this function until closed below.
    let rc = unsafe {
        libc::connect(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            addr_len,
        )
    };
    if rc == 0 {
        unsafe { libc::close(fd) };
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    unsafe { libc::close(fd) };
    match err.raw_os_error() {
        Some(libc::EAGAIN) | Some(libc::EINPROGRESS) | Some(libc::EALREADY) => Ok(true),
        Some(libc::ECONNREFUSED) | Some(libc::ENOENT) => Ok(false),
        _ => Err(err),
    }
}

/// Longest temporary basename that still fits under `dir` in `sun_path`.
fn temp_name_budget(dir: &Path) -> io::Result<usize> {
    let dir_len = dir.as_os_str().as_bytes().len();
    // The joined path is `dir` + `/` + basename.
    MAX_SUN_PATH
        .checked_sub(dir_len)
        .and_then(|remaining| remaining.checked_sub(1))
        .filter(|budget| *budget > 0)
        .ok_or_else(|| {
            invalid_input(format!(
                "vsock socket directory {} leaves no room for a temporary socket",
                dir.display()
            ))
        })
}

/// Temporary basename that always fits under `dir`.
///
/// Only uniqueness within `dir` matters: the trailing pid/sequence digits
/// carry it, so a tight budget keeps the tail of the name instead of
/// producing a path longer than the final one.
fn temp_socket_name(seq: u64, budget: usize) -> String {
    let full = format!(".vsock-tmp-{}-{seq}", std::process::id());
    if full.len() <= budget {
        return full;
    }
    // `full` is ASCII, so slicing at a byte boundary cannot split a character.
    full[full.len() - budget..].to_owned()
}

/// Binds under a unique temporary name, tightens permissions, then publishes
/// the socket at `path` with a hard link. `link(2)` fails atomically with
/// `EEXIST` instead of replacing an existing name, so a racing binder cannot
/// be clobbered.
fn bind_private_then_publish(
    path: &Path,
    dir: &Path,
    backlog: i32,
) -> io::Result<std::os::unix::net::UnixListener> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const TEMP_ATTEMPTS: u64 = 64;
    // The final name may sit exactly at the sun_path limit, and binding a
    // socket at such a name is rejected by the standard library even though
    // link(2) can publish it. Fit the temporary name to the budget left under
    // `dir`; a stale socket or a truncated-name collision only means this
    // candidate is taken, so advance to the next one rather than unlinking a
    // name another binder may be about to publish.
    let budget = temp_name_budget(dir)?;
    let mut bound = None;
    let mut last_err = None;
    for _ in 0..TEMP_ATTEMPTS {
        let name = temp_socket_name(NEXT_TEMP.fetch_add(1, Ordering::Relaxed), budget);
        let temp = dir.join(name);
        match bind_unix_listener(&temp, backlog) {
            Ok(listener) => {
                bound = Some((listener, temp));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => last_err = Some(err),
            Err(err) => return Err(err),
        }
    }
    let (listener, temp) = bound.ok_or_else(|| {
        last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!(
                    "no free temporary vsock socket name under {}",
                    dir.display()
                ),
            )
        })
    })?;
    let publish = (|| -> io::Result<()> {
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
        fs::hard_link(&temp, path)?;
        Ok(())
    })();
    // The temporary name never outlives this call, success or failure.
    let _ = fs::remove_file(&temp);
    publish?;
    Ok(listener)
}

/// Checks that the Firecracker device socket can be dialled by its full path.
///
/// Firecracker binds `vsock.sock` relative to its working directory, so it
/// tolerates a deep work directory; the host dials the absolute path and is
/// limited by `sun_path`. Validate at bind time so an over-long path fails the
/// launch with a diagnostic instead of publishing a route whose every dial
/// fails.
pub(crate) fn validate_dial_path(vsock_uds: &Path) -> io::Result<()> {
    unix_sockaddr(vsock_uds).map(drop)
}

/// Opens a host-initiated connection to `port` through the Firecracker device
/// socket, performing the `CONNECT`/`OK` handshake within `timeout`.
///
/// The returned stream is a raw, blocking `tokio` stream positioned exactly
/// after the acknowledgement: no guest byte is consumed past the `\n`.
pub(crate) async fn connect_guest(
    vsock_uds: &Path,
    port: u32,
    timeout: Duration,
) -> io::Result<tokio::net::UnixStream> {
    validate_guest_port(port)?;
    // Fix the deadline before enqueueing the blocking handshake so time spent
    // waiting for a blocking-pool slot is charged to the caller's timeout.
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| invalid_input("vsock connect timeout is too large"))?;
    let async_deadline = tokio::time::Instant::from_std(deadline);
    let uds = vsock_uds.to_path_buf();
    let task = tokio::task::spawn_blocking(move || connect_guest_blocking(&uds, port, deadline));
    let std_stream = match tokio::time::timeout_at(async_deadline, task).await {
        Ok(joined) => joined
            .map_err(|err| io::Error::other(format!("vsock handshake task failed: {err}")))??,
        // The queued task observes the expired deadline and returns promptly.
        Err(_) => return Err(timed_out("connecting to the Firecracker vsock socket")),
    };
    // `connect_guest_blocking` leaves the socket non-blocking for tokio.
    tokio::net::UnixStream::from_std(std_stream)
}

fn connect_guest_blocking(
    vsock_uds: &Path,
    port: u32,
    deadline: Instant,
) -> io::Result<std::os::unix::net::UnixStream> {
    if Instant::now() >= deadline {
        return Err(timed_out("connecting to the Firecracker vsock socket"));
    }
    let mut stream = connect_unix_nonblocking(vsock_uds, deadline)?;
    let request = format!("CONNECT {port}\n");
    write_all_deadline(&mut stream, request.as_bytes(), deadline)?;
    let ack = read_ack(&mut stream, deadline)?;
    validate_ack(&ack)?;
    Ok(stream)
}

fn validate_guest_port(port: u32) -> io::Result<()> {
    if port == 0 || port >= VSOCK_PORT_LIMIT {
        return Err(invalid_input(format!(
            "vsock guest port {port} is outside the usable range 1..{VSOCK_PORT_LIMIT}"
        )));
    }
    Ok(())
}

/// Non-blocking `connect(2)` with a deadline. Unix-domain connects complete
/// immediately unless the listener's backlog is full, in which case the kernel
/// reports `EAGAIN` and we retry until the deadline.
fn connect_unix_nonblocking(path: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let (addr, addr_len) = unix_sockaddr(path)?;
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh socket; ownership moves into `stream`.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream.set_nonblocking(true)?;
    loop {
        let rc = unsafe {
            libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addr_len,
            )
        };
        if rc == 0 {
            return Ok(stream);
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EINPROGRESS) | Some(libc::EALREADY) => {
                wait_fd(fd, libc::POLLOUT, deadline)?;
                let so_error = take_so_error(fd)?;
                if so_error == 0 {
                    return Ok(stream);
                }
                return Err(io::Error::from_raw_os_error(so_error));
            }
            Some(libc::EAGAIN) => {
                if Instant::now() >= deadline {
                    return Err(timed_out("connecting to the Firecracker vsock socket"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            _ => return Err(err),
        }
    }
}

fn take_so_error(fd: RawFd) -> io::Result<i32> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            &mut value as *mut libc::c_int as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

fn unix_sockaddr(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() {
        return Err(invalid_input("vsock Unix socket path is empty"));
    }
    if bytes.len() > MAX_SUN_PATH {
        return Err(invalid_input(format!(
            "vsock Unix socket path is {} bytes, above the {MAX_SUN_PATH}-byte sun_path limit",
            bytes.len()
        )));
    }
    // The kernel stops at the first NUL, so an interior NUL would silently
    // address a different socket than the caller named.
    if bytes.contains(&0) {
        return Err(invalid_input("vsock Unix socket path contains NUL"));
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (index, byte) in bytes.iter().enumerate() {
        addr.sun_path[index] = *byte as libc::c_char;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    Ok((addr, len as libc::socklen_t))
}

fn wait_fd(fd: RawFd, events: libc::c_short, deadline: Instant) -> io::Result<()> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(timed_out("waiting for the Firecracker vsock socket"));
        }
        let millis = (deadline - now).as_millis().min(i32::MAX as u128) as libc::c_int;
        let mut poll_fd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut poll_fd, 1, millis) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(timed_out("waiting for the Firecracker vsock socket"));
        }
        if poll_fd.revents & events != 0 {
            return Ok(());
        }
        if poll_fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("vsock socket poll reported revents {:#x}", poll_fd.revents),
            ));
        }
    }
}

fn write_all_deadline(
    stream: &mut UnixStream,
    mut bytes: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        match stream.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write the vsock CONNECT request",
                ));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                wait_fd(stream.as_raw_fd(), libc::POLLOUT, deadline)?
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Reads the acknowledgement one byte at a time so no byte following the
/// terminating newline is consumed.
fn read_ack(stream: &mut UnixStream, deadline: Instant) -> io::Result<Vec<u8>> {
    let fd = stream.as_raw_fd();
    let mut ack = Vec::with_capacity(16);
    loop {
        let mut byte = [0_u8; 1];
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Firecracker closed the vsock connection before the CONNECT acknowledgement",
                ));
            }
            Ok(_) => {
                ack.push(byte[0]);
                if byte[0] == b'\n' {
                    return Ok(ack);
                }
                if ack.len() >= MAX_ACK_BYTES {
                    return Err(invalid_data(format!(
                        "Firecracker vsock acknowledgement exceeds {MAX_ACK_BYTES} bytes"
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                wait_fd(fd, libc::POLLIN, deadline)?
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Accepts exactly `OK <digits>\n`. A bare `u32::from_str` would also accept a
/// leading `+`, hence the explicit digit check.
fn validate_ack(ack: &[u8]) -> io::Result<u32> {
    if ack.len() > MAX_ACK_BYTES || !ack.ends_with(b"\n") {
        return Err(invalid_data("malformed Firecracker vsock acknowledgement"));
    }
    let body = &ack[..ack.len() - 1];
    let digits = body.strip_prefix(b"OK ").ok_or_else(|| {
        invalid_data("Firecracker vsock acknowledgement is missing the OK prefix")
    })?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(invalid_data(
            "Firecracker vsock acknowledgement has a non-numeric host port",
        ));
    }
    let text = std::str::from_utf8(digits)
        .map_err(|_| invalid_data("Firecracker vsock acknowledgement is not valid UTF-8"))?;
    text.parse::<u32>()
        .map_err(|_| invalid_data("Firecracker vsock acknowledgement host port overflows u32"))
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("timed out {what}"))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        net::Shutdown,
        os::unix::{
            fs::{symlink, MetadataExt},
            net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream},
        },
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::sandbox::vsock::fixture::{self, FakeMuxer};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "aenv-vsock-{label}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn uds(&self) -> PathBuf {
            self.0.join("vsock.sock")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn service_socket_path_appends_port_to_the_path() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let path = service_socket_path(Path::new("/run/fc/vsock.sock"), 5000);
        assert_eq!(path, PathBuf::from("/run/fc/vsock.sock_5000"));
        let relative = service_socket_path(Path::new("vsock.sock"), 49983);
        assert_eq!(relative, PathBuf::from("vsock.sock_49983"));
        // The fixture duplicates these two rules so it can be included from
        // `tests/` without the crate; keep the copies honest.
        assert_eq!(
            fixture::service_path(Path::new("/run/fc/vsock.sock"), 5000),
            path
        );
        assert_eq!(fixture::GUEST_PORT_LIMIT, VSOCK_PORT_LIMIT);
    }

    #[tokio::test]
    async fn bind_service_rejects_reserved_ports() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("ports");
        for port in [0_u32, VSOCK_PORT_LIMIT, u32::MAX] {
            let err = bind_service(&dir.uds(), port).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "port {port}");
        }
    }

    #[tokio::test]
    async fn bind_service_rejects_overlong_paths() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("longpath");
        let long = dir.path().join("x".repeat(120));
        let err = bind_service(&long, 5000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn bind_service_accepts_a_path_at_the_sun_path_limit() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("sunlimit");
        let suffix = "_5000";
        let dir_len = dir.path().as_os_str().as_bytes().len();
        let name_len = MAX_SUN_PATH - dir_len - 1 - suffix.len();
        assert!(name_len > 0);
        let base = dir.path().join("y".repeat(name_len));
        assert_eq!(
            service_socket_path(&base, 5000)
                .as_os_str()
                .as_bytes()
                .len(),
            MAX_SUN_PATH
        );
        let listener = bind_service(&base, 5000).expect("bind at exact limit");
        drop(listener);
    }

    #[tokio::test]
    async fn bind_service_fits_the_temp_name_under_a_long_parent() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("tmplen");
        // The old fixed-length temporary basename (".vsock-tmp-<pid>-<seq>")
        // is at least 14 bytes, so a parent this long made the temporary path
        // exceed MAX_SUN_PATH even though the final path fits. Derive the
        // length from this process so the regression is deterministic.
        let old_temp_len = format!(".vsock-tmp-{}-0", std::process::id()).len();
        let parent_len = MAX_SUN_PATH - old_temp_len;
        let root_len = dir.path().as_os_str().as_bytes().len();
        assert!(
            parent_len > root_len + 1,
            "test temp dir is {root_len} bytes, leaving no room for the fixture"
        );
        let parent = dir.path().join("d".repeat(parent_len - root_len - 1));
        fs::create_dir_all(&parent).unwrap();
        assert_eq!(parent.as_os_str().as_bytes().len(), parent_len);

        // Short final basename: "vsock_5000" is 10 bytes, so the published
        // path stays under the limit while the old temp path was over it.
        let base = parent.join("vsock");
        let published = service_socket_path(&base, 5000);
        assert_eq!(published.as_os_str().as_bytes().len(), parent_len + 11);
        assert!(published.as_os_str().as_bytes().len() <= MAX_SUN_PATH);
        assert!(parent.as_os_str().as_bytes().len() + 1 + old_temp_len > MAX_SUN_PATH);

        let listener = bind_service(&base, 5000).expect("bind with a long parent directory");
        let client = StdUnixStream::connect(&published).unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        drop((client, accepted));

        // Publishing removes the temporary socket on every path.
        let leftovers: Vec<_> = fs::read_dir(&parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.as_bytes().starts_with(b".vsock-tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary sockets left behind: {leftovers:?}"
        );
    }

    #[tokio::test]
    async fn bind_service_refuses_symlink_without_following_it() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("symlink");
        let target = dir.path().join("target");
        fs::write(&target, b"do not touch").unwrap();
        let path = service_socket_path(&dir.uds(), 5000);
        symlink(&target, &path).unwrap();

        let err = bind_service(&dir.uds(), 5000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"do not touch");
    }

    #[tokio::test]
    async fn bind_service_refuses_non_socket_files() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("regular");
        let path = service_socket_path(&dir.uds(), 5000);
        fs::write(&path, b"not a socket").unwrap();
        let err = bind_service(&dir.uds(), 5000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&path).unwrap(), b"not a socket");
    }

    #[tokio::test]
    async fn bind_service_uses_a_shallow_accept_queue() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("backlogdepth");
        let _listener = bind_service(&dir.uds(), 5000).unwrap();
        let path = service_socket_path(&dir.uds(), 5000);
        let mut queued = 0;
        for _ in 0..64 {
            match nonblocking_connect(&path) {
                Ok(()) => queued += 1,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        assert!(queued > 0, "no connection was queued");
        assert!(
            queued <= 12,
            "accept queue admitted {queued} connects for backlog 8"
        );
        let err = bind_service_with_backlog(&dir.uds(), 5001, 9).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn bind_service_never_steals_a_live_socket() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("live");
        let path = service_socket_path(&dir.uds(), 5000);
        let live = StdUnixListener::bind(&path).unwrap();
        let listener = bind_service(&dir.uds(), 5000).unwrap_err();
        assert_eq!(listener.kind(), io::ErrorKind::AddrInUse);

        // The original listener must still own the path and accept clients.
        let client = StdUnixStream::connect(&path).unwrap();
        let (accepted, _) = live.accept().unwrap();
        drop((client, accepted));

        // Binding twice through the helper is also refused while live.
        let first = bind_service(&dir.uds(), 5001).unwrap();
        let err = bind_service(&dir.uds(), 5001).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        drop(first);
    }

    #[tokio::test]
    async fn bind_service_replaces_stale_socket_with_private_mode() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("stale");
        let path = service_socket_path(&dir.uds(), 5000);
        drop(StdUnixListener::bind(&path).unwrap());
        assert!(path.exists());

        let listener = bind_service(&dir.uds(), 5000).unwrap();
        let mode = fs::metadata(&path).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600, "published socket must be owner-only");

        let client = StdUnixStream::connect(&path).unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        drop((client, accepted));
    }

    #[tokio::test]
    async fn connect_guest_reads_exactly_through_the_ack_newline() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("handshake");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let guest = muxer.guest_listen(5004).unwrap();
        let guest_task = tokio::spawn(async move {
            let mut stream = guest.accept().await.unwrap();
            // Deliberately one write: it may coalesce with the muxer's ack.
            stream.write_all(b"hello-from-guest").await.unwrap();
            let mut buf = [0_u8; 4];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
        });

        let mut host = tokio::time::timeout(
            Duration::from_secs(5),
            connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(2)),
        )
        .await
        .expect("connect_guest timed out")
        .expect("connect_guest failed");

        let mut greeting = [0_u8; 16];
        host.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"hello-from-guest");
        host.write_all(b"ping").await.unwrap();
        guest_task.await.unwrap();
    }

    async fn assert_ack_rejected(reply: &[u8], timeout: Duration) {
        let dir = TestDir::new("badack");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let _guest = muxer.guest_listen(5004).unwrap();
        muxer.set_ack_reply(Some(reply.to_vec()));
        let err = connect_guest(&muxer.uds_path(), 5004, timeout)
            .await
            .expect_err("bad ack must be rejected");
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::InvalidData
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
            ),
            "unexpected error for {reply:?}: {err}"
        );
    }

    #[tokio::test]
    async fn connect_guest_rejects_malformed_acks() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        assert_ack_rejected(b"OKAY\n", Duration::from_millis(500)).await;
        assert_ack_rejected(b"OK +5\n", Duration::from_millis(500)).await;
        assert_ack_rejected(b"OK 12x4\n", Duration::from_millis(500)).await;
        assert_ack_rejected(b"OK \n", Duration::from_millis(500)).await;
        assert_ack_rejected(b"OK 1234", Duration::from_millis(150)).await;
        let mut oversized = vec![b'1'; MAX_ACK_BYTES + 16];
        oversized.push(b'\n');
        assert_ack_rejected(&oversized, Duration::from_millis(500)).await;
    }

    #[tokio::test]
    async fn connect_guest_times_out_when_the_device_stalls() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("acktimeout");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let _guest = muxer.guest_listen(5004).unwrap();
        muxer.set_ack_delay(Duration::from_millis(500));

        let started = Instant::now();
        let err = connect_guest(&muxer.uds_path(), 5004, Duration::from_millis(50))
            .await
            .expect_err("delayed ack must time out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[tokio::test]
    async fn connect_guest_rejects_reserved_ports_before_dialing() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        for port in [0_u32, VSOCK_PORT_LIMIT] {
            let err = connect_guest(
                Path::new("/nonexistent/vsock.sock"),
                port,
                Duration::from_millis(50),
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[tokio::test]
    async fn connect_guest_rejects_an_overflowing_timeout() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let err = connect_guest(Path::new("/nonexistent/vsock.sock"), 5000, Duration::MAX)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn connect_guest_rejects_an_expired_deadline() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let err = connect_guest(Path::new("/nonexistent/vsock.sock"), 5000, Duration::ZERO)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    fn nonblocking_connect(path: &Path) -> io::Result<()> {
        let (address, length) = unix_sockaddr(path)?;
        let fd = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let rc = unsafe {
            libc::connect(
                fd,
                &address as *const libc::sockaddr_un as *const libc::sockaddr,
                length,
            )
        };
        let result = if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        unsafe { libc::close(fd) };
        result
    }

    #[tokio::test]
    async fn bind_service_probes_a_full_backlog_without_blocking() {
        let _heavy = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("backlog");
        let path = service_socket_path(&dir.uds(), 5000);
        let live = StdUnixListener::bind(&path).unwrap();
        let mut queued = 0;
        for _ in 0..512 {
            match nonblocking_connect(&path) {
                Ok(()) => queued += 1,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        assert!(queued > 0, "could not fill the listener backlog");

        let started = Instant::now();
        let err = bind_service(&dir.uds(), 5000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "liveness probe blocked for {:?} on a full accept queue",
            started.elapsed()
        );
        drop(live);
    }

    #[tokio::test]
    async fn connect_guest_reports_missing_device_socket() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("nodevice");
        let err = connect_guest(&dir.uds(), 5004, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn connect_guest_fails_when_no_guest_listener_exists() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("noguest");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let err = connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(1))
            .await
            .expect_err("missing guest listener must fail");
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
            ),
            "unexpected error: {err}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connect_guest_handles_concurrent_connections() {
        let _heavy = crate::sandbox::vsock::FD_HEAVY.write().await;
        const CONNECTIONS: usize = 32;
        let dir = TestDir::new("concurrent");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let guest = muxer.guest_listen(5004).unwrap();

        let server = tokio::spawn(async move {
            let mut tasks = Vec::with_capacity(CONNECTIONS);
            for _ in 0..CONNECTIONS {
                let mut stream = guest.accept().await.unwrap();
                tasks.push(tokio::spawn(async move {
                    let mut buf = [0_u8; 8];
                    stream.read_exact(&mut buf).await.unwrap();
                    stream.write_all(&buf).await.unwrap();
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
        });

        let mut clients = Vec::with_capacity(CONNECTIONS);
        for index in 0..CONNECTIONS {
            let uds = muxer.uds_path();
            clients.push(tokio::spawn(async move {
                let mut stream = connect_guest(&uds, 5004, Duration::from_secs(5))
                    .await
                    .unwrap();
                let payload = (index as u64).to_be_bytes();
                stream.write_all(&payload).await.unwrap();
                let mut echo = [0_u8; 8];
                stream.read_exact(&mut echo).await.unwrap();
                assert_eq!(echo, payload);
            }));
        }
        for client in clients {
            client.await.unwrap();
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fixture_enforces_the_device_connection_limit() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("cap");
        let muxer = FakeMuxer::with_limits(dir.path(), 4, Duration::from_secs(2)).unwrap();
        let host =
            tokio::net::UnixListener::bind(service_socket_path(&muxer.uds_path(), 5000)).unwrap();

        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(muxer.guest_dial(5000).await.unwrap());
        }
        let err = muxer.guest_dial(5000).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);

        // Releasing a slot admits the next connection again.
        held.pop();
        held.push(muxer.guest_dial(5000).await.unwrap());
        drop((held, host));
    }

    #[tokio::test]
    async fn fixture_denies_slow_silent_host_peers() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("slowpeer");
        let muxer = FakeMuxer::with_limits(dir.path(), 8, Duration::from_millis(100)).unwrap();
        let _guest = muxer.guest_listen(5004).unwrap();

        let mut raw = StdUnixStream::connect(muxer.uds_path()).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0_u8; 1];
        let read = raw.read(&mut buf).unwrap_or(0);
        assert_eq!(read, 0, "silent peer should be disconnected by the muxer");
    }

    #[tokio::test]
    async fn fixture_rejects_malformed_connect_requests() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("malformed");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let _guest = muxer.guest_listen(5004).unwrap();

        let payloads: Vec<Vec<u8>> = vec![
            b"HELLO 5004\n".to_vec(),
            b"CONNECT\n".to_vec(),
            b"CONNECT abc\n".to_vec(),
            b"CONNECT 9999999999\n".to_vec(), // above the guest port limit
            vec![b'x'; 64],
        ];
        for payload in payloads {
            let mut stream = StdUnixStream::connect(muxer.uds_path()).unwrap();
            let _ = stream.write_all(&payload);
            let _ = stream.shutdown(Shutdown::Write);
            let mut buf = [0_u8; 1];
            match stream.read(&mut buf) {
                Ok(0) => {}
                Ok(_) => panic!("muxer echoed data for malformed request {payload:?}"),
                Err(err) => assert_eq!(err.kind(), io::ErrorKind::ConnectionReset),
            }
        }
    }

    #[tokio::test]
    // This models generic Unix-domain half-close semantics in the fixture. It
    // is NOT a claim about real Firecracker: FC 1.15 does not propagate a
    // one-sided shutdown across its UDS muxer (see tools-image/README.md).
    async fn fixture_generic_unix_half_close_is_not_real_fc() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("guesttohost");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let listener = bind_service(&muxer.uds_path(), 5000).unwrap();

        let mut guest = muxer.guest_dial(5000).await.unwrap();
        let (mut host, _) = listener.accept().await.unwrap();

        host.write_all(b"to-guest").await.unwrap();
        let mut greeting = [0_u8; 8];
        guest.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"to-guest");

        guest.write_all(b"to-host!").await.unwrap();
        guest.shutdown().await.unwrap();
        let mut request = Vec::new();
        host.read_to_end(&mut request).await.unwrap();
        assert_eq!(request, b"to-host!");

        host.write_all(b"bye").await.unwrap();
        drop(host);
        let mut tail = [0_u8; 3];
        guest.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"bye");
    }

    #[tokio::test]
    async fn fixture_frees_guest_slot_after_host_close_expiry() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("guestkill");
        let muxer = FakeMuxer::with_kill_timeout(
            dir.path(),
            1,
            Duration::from_secs(2),
            Duration::from_millis(100),
        )
        .unwrap();
        let path = fixture::service_path(&muxer.uds_path(), 5000);
        let host_listener = StdUnixListener::bind(&path).unwrap();
        let guest = muxer.guest_dial(5000).await.unwrap();
        let (host_side, _) = tokio::task::spawn_blocking(move || host_listener.accept())
            .await
            .unwrap()
            .unwrap();
        // The host peer closes; the guest stays silent. Firecracker kills the
        // entry after CONN_SHUTDOWN_TIMEOUT and the slot comes back.
        drop(host_side);
        tokio::time::timeout(Duration::from_secs(2), async {
            while muxer.table_len() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("slot was not released at the kill timeout");
        drop(guest);
    }

    #[tokio::test]
    async fn fixture_failed_guest_connect_consumes_no_slot() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("failfast");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        // No host listener at <uds>_5000: the guest connect fails and
        // Firecracker inserts no table entry.
        let err = muxer.guest_dial(5000).await.unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ),
            "unexpected error: {err}"
        );
        assert_eq!(muxer.table_len(), 0);
        assert_eq!(muxer.active_connections(), 0);
    }

    #[tokio::test]
    async fn fixture_drops_host_connect_at_cap_without_handshake() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("hostcap");
        let muxer = FakeMuxer::with_limits(dir.path(), 2, Duration::from_secs(2)).unwrap();
        let path = fixture::service_path(&muxer.uds_path(), 5000);
        let host_listener = StdUnixListener::bind(&path).unwrap();
        let _guest_one = muxer.guest_dial(5000).await.unwrap();
        let _guest_two = muxer.guest_dial(5000).await.unwrap();
        assert_eq!(muxer.table_len(), 2);
        let _guest_listener = muxer.guest_listen(5004).unwrap();

        let mut raw = StdUnixStream::connect(muxer.uds_path()).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        raw.write_all(b"CONNECT 5004\n").unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(
            raw.read(&mut byte).unwrap_or(0),
            0,
            "host connection at full table must be dropped without an OK"
        );
        drop(host_listener);
    }

    #[tokio::test]
    async fn fixture_frees_host_initiated_slot_at_expiry_with_silent_guest() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("hostkill");
        let muxer = FakeMuxer::with_kill_timeout(
            dir.path(),
            1,
            Duration::from_secs(2),
            Duration::from_millis(100),
        )
        .unwrap();
        let guest = muxer.guest_listen(5004).unwrap();
        let host = connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(2))
            .await
            .unwrap();
        let guest_side = guest.accept().await.unwrap();
        drop(host);
        tokio::time::timeout(Duration::from_secs(2), async {
            while muxer.table_len() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("host-initiated slot was not released at expiry");
        let mut second = connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(2))
            .await
            .unwrap();
        second.write_all(b"ping").await.unwrap();
        drop(guest_side);
    }

    #[tokio::test]
    async fn fixture_drop_wakes_accept_without_the_device_path() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("dropwake");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        // Drop must not depend on connecting to the device path (a full
        // backlog or an unlinked path used to deadlock the accept join).
        fs::remove_file(muxer.uds_path()).unwrap();
        let started = Instant::now();
        drop(muxer);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "fixture Drop blocked for {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn fixture_reset_aborts_live_streams_but_keeps_listeners() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("reset");
        let muxer = FakeMuxer::new(dir.path()).unwrap();
        let guest = muxer.guest_listen(5004).unwrap();

        let mut first_host = connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(2))
            .await
            .unwrap();
        let mut first_guest = guest.accept().await.unwrap();
        first_guest.write_all(b"x").await.unwrap();
        let mut byte = [0_u8; 1];
        first_host.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"x");

        muxer.reset_all();
        match first_host.read(&mut byte).await {
            Ok(0) => {}
            Err(err) => assert_eq!(err.kind(), io::ErrorKind::ConnectionReset),
            Ok(n) => panic!("reset stream still delivered {n} bytes"),
        }

        // The guest listener survived the reset and accepts new connections.
        let mut second_host = connect_guest(&muxer.uds_path(), 5004, Duration::from_secs(2))
            .await
            .unwrap();
        let mut second_guest = guest.accept().await.unwrap();
        second_guest.write_all(b"y").await.unwrap();
        second_host.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"y");
    }

    #[tokio::test]
    async fn fixture_reset_releases_connection_slots_immediately() {
        let _guard = crate::sandbox::vsock::FD_HEAVY.write().await;
        let dir = TestDir::new("resetslots");
        // Duration::MAX disables the peer watcher, so only reset_all or a drop
        // can free these slots: the regression under test is that a snapshot
        // reset must not leave a guest connection counted against the cap.
        let muxer =
            FakeMuxer::with_kill_timeout(dir.path(), 2, Duration::from_secs(2), Duration::MAX)
                .unwrap();
        let host = StdUnixListener::bind(fixture::service_path(&muxer.uds_path(), 5000)).unwrap();

        let first = muxer.guest_dial(5000).await.unwrap();
        let second = muxer.guest_dial(5000).await.unwrap();
        assert_eq!(muxer.table_len(), 2);
        let err = muxer.guest_dial(5000).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);

        muxer.reset_all();
        assert_eq!(
            muxer.table_len(),
            0,
            "reset must release slots owned by still-open guest streams"
        );

        // No sleeping or waiting for a kill timeout: the next guest dial is
        // admitted immediately after the reset.
        let third = muxer
            .guest_dial(5000)
            .await
            .expect("guest connection after reset must be admitted");
        assert_eq!(muxer.table_len(), 1);
        drop((first, second, third, host));
    }
}
