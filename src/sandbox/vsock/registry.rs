//! Fixed port allowlist and the host-side service registry.
//!
//! The guest can only reach host code through the ports named by
//! [`ServicePort`]. There is deliberately no API that maps a guest-chosen port,
//! path or address to a host resource: each allowlisted port is served by a
//! handler registered by trusted host code, or not bound at all.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, RwLock};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;

use super::endpoint::{Activity, AdmissionPermits};
use crate::types::SandboxId;
use crate::vsock_spec::ServicePort;

/// A guest-initiated connection admitted by the broker.
///
/// Reads and writes count as activity for the idle sweeper, and dropping the
/// value releases the per-service, per-sandbox and node-wide admission permits.
pub struct GuestConnection {
    pub sandbox_id: SandboxId,
    pub port: ServicePort,
    stream: UnixStream,
    activity: Arc<Activity>,
    _permits: AdmissionPermits,
    _gauge: super::endpoint::ActiveGuard,
}

impl GuestConnection {
    pub(super) fn new(
        sandbox_id: SandboxId,
        port: ServicePort,
        stream: UnixStream,
        activity: Arc<Activity>,
        permits: AdmissionPermits,
    ) -> Self {
        Self {
            sandbox_id,
            port,
            stream,
            activity,
            _permits: permits,
            _gauge: super::endpoint::ActiveGuard::new("guest", port.name()),
        }
    }
}

impl AsyncRead for GuestConnection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.stream).poll_read(cx, buf);
        if poll.is_ready() {
            self.activity.touch();
        }
        poll
    }
}

impl AsyncWrite for GuestConnection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.stream).poll_write(cx, buf);
        if poll.is_ready() {
            self.activity.touch();
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Host-side handler for one guest-initiated service port.
#[async_trait]
pub trait VsockService: Send + Sync + 'static {
    /// Serves one connection. The connection is closed when this returns or
    /// when the sandbox stops (the task is aborted).
    async fn serve(&self, connection: GuestConnection);
}

/// Registry mapping allowlisted ports to handlers.
///
/// Listeners are bound when a sandbox starts, so handlers must be registered
/// before the sandboxes that use them are created.
#[derive(Default)]
pub struct VsockServices {
    handlers: RwLock<HashMap<ServicePort, Arc<dyn VsockService>>>,
}

impl VsockServices {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process-wide registry consulted by Firecracker sandboxes.
    pub fn global() -> &'static Self {
        static GLOBAL: LazyLock<VsockServices> = LazyLock::new(VsockServices::new);
        &GLOBAL
    }

    /// Registers `service` for `port`, returning the handler it replaces.
    pub fn register(
        &self,
        port: ServicePort,
        service: Arc<dyn VsockService>,
    ) -> Option<Arc<dyn VsockService>> {
        self.handlers
            .write()
            .expect("vsock service registry lock poisoned")
            .insert(port, service)
    }

    pub fn unregister(&self, port: ServicePort) -> Option<Arc<dyn VsockService>> {
        self.handlers
            .write()
            .expect("vsock service registry lock poisoned")
            .remove(&port)
    }

    pub(super) fn registered(&self) -> Vec<(ServicePort, Arc<dyn VsockService>)> {
        let mut handlers: Vec<_> = self
            .handlers
            .read()
            .expect("vsock service registry lock poisoned")
            .iter()
            .map(|(port, service)| (*port, Arc::clone(service)))
            .collect();
        handlers.sort_by_key(|(port, _)| *port);
        handlers
    }
}
