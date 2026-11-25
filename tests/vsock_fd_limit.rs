//! Process-wide vsock descriptor-budget proof.
//!
//! The parent re-execs this test binary with RLIMIT_NOFILE=512. The child
//! creates four sandbox brokers, floods their guest service sockets, and keeps
//! host-initiated envd connects working. This is intentionally an integration
//! child rather than a library-test harness: the library test binary raises
//! its own soft limit so its 944-test parallel suite is not an fd-contention
//! experiment.

use std::process::Command;
use std::sync::Arc;

use agentenv::cfg::ConfigManager;
use agentenv::sandbox::vsock::{
    GuestConnection, HostService, ServicePort, VsockEndpoint, VsockLimits, VsockService,
    VsockServices,
};
use agentenv::types::SandboxId;
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

const CHILD_ENV: &str = "AENV_VSOCK_FD_CHILD";
const ENVD_PORT: u16 = 49_983;

struct Hold;

#[async_trait]
impl VsockService for Hold {
    async fn serve(&self, _connection: GuestConnection) {
        std::future::pending::<()>().await;
    }
}

async fn fake_firecracker_vsock(path: std::path::PathBuf) {
    let listener = UnixListener::bind(path).unwrap();
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(async move {
            let mut request = Vec::new();
            let mut reader = BufReader::new(&mut stream);
            if reader.read_until(b'\n', &mut request).await.is_err() {
                return;
            }
            if !request.starts_with(b"CONNECT 49983\n") {
                return;
            }
            if reader.get_mut().write_all(b"OK 40000\n").await.is_err() {
                return;
            }
            let mut buf = [0_u8; 4096];
            loop {
                let count = match reader.get_mut().read(&mut buf).await {
                    Ok(count) => count,
                    Err(_) => return,
                };
                if count == 0 {
                    return;
                }
                if reader.get_mut().write_all(&buf[..count]).await.is_err() {
                    return;
                }
            }
        });
    }
}

fn service_path(endpoint: &VsockEndpoint, port: u32) -> std::path::PathBuf {
    let mut path = endpoint.uds_path().as_os_str().to_os_string();
    path.push(format!("_{port}"));
    path.into()
}

async fn child_scenario() {
    ConfigManager::init_global().unwrap();
    let config = ConfigManager::global_config();
    let limits = VsockLimits::from_config(&config.vsock);
    let mut sandboxes = Vec::new();

    for _ in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let mux_path = dir.path().join("vsock.sock");
        let mux_task = tokio::spawn(fake_firecracker_vsock(mux_path));
        let services = VsockServices::new();
        services.register(ServicePort::GitMirror, Arc::new(Hold));
        let endpoint =
            VsockEndpoint::bind(SandboxId::new(), dir.path(), ENVD_PORT, &limits, &services)
                .unwrap();
        sandboxes.push((dir, endpoint, mux_task));
    }

    let in_flight = Arc::new(Semaphore::new(16));
    let mut flood = Vec::new();
    for (_, endpoint, _) in &sandboxes {
        let path = service_path(endpoint, ServicePort::GitMirror.port());
        for _ in 0..200 {
            let path = path.clone();
            let slot = Arc::clone(&in_flight).acquire_owned().await.unwrap();
            flood.push(tokio::spawn(async move {
                let result = UnixStream::connect(path).await.ok();
                drop(slot);
                result
            }));
        }
    }
    let mut guest_streams = Vec::new();
    for task in flood {
        if let Some(stream) = task.await.unwrap() {
            guest_streams.push(stream);
        }
    }

    for (_, endpoint, _) in &sandboxes {
        let mut stream = endpoint.connect(HostService::Envd).await.unwrap();
        stream.write_all(b"ok").await.unwrap();
        let mut reply = [0_u8; 2];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ok");
    }

    let stats: Vec<_> = sandboxes
        .iter()
        .map(|(_, endpoint, _)| endpoint.stats())
        .collect();
    let fd_shed: u64 = stats.iter().map(|stat| stat.guest_shed_fd_budget).sum();
    let breaker_trips: u64 = stats.iter().map(|stat| stat.breaker_trips).sum();
    let accept_errors: u64 = stats.iter().map(|stat| stat.guest_accept_errors).sum();
    assert!(
        fd_shed + breaker_trips > 0,
        "fd budget/breaker did not shed: {stats:?}"
    );
    assert_eq!(accept_errors, 0, "listener reached EMFILE: {stats:?}");
    drop(guest_streams);
    println!("VSOCK_FD_CHILD_OK stats={stats:?}");
}

#[test]
fn fd_budget_child_scenario() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()
        .unwrap()
        .block_on(child_scenario());
}

#[test]
fn fd_budget_survives_nofile_512_child() {
    if std::env::var_os(CHILD_ENV).is_some() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("fd_budget_child_scenario")
            .arg("--nocapture")
            .env(CHILD_ENV, "1");
        unsafe {
            command.pre_exec(|| {
                nix::sys::resource::setrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE, 512, 512)
                    .map_err(std::io::Error::other)
            });
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("VSOCK_FD_CHILD_OK"));
    }
}
