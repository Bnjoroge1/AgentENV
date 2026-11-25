//! Test-only host services for the vsock e2e harness.
//!
//! `gen.sh` appends this module to a COPY of `src/bin/server.rs` (renaming its
//! `main`), producing the `vsock_e2e_server` binary in the build tree only. The
//! repository's product code is never modified. The binary is identical to the
//! stock server except that it registers handlers for the guest-to-host
//! service ports, which the product does not (yet) register in-tree, so the
//! broker's per-service/per-sandbox/node caps, idle sweeper and cross-sandbox
//! isolation can be exercised end to end:
//!
//! * 5000 (git):      banner `e2e:<sandbox-id>:5000\n`, then echo
//! * 5001 (cache):    silent sink: reads and discards, never replies
//! * 5003 (services): banner `e2e:<sandbox-id>:5003\n`, then echo
//!
//! Metric `e2e_service_connections_total{port}` counts accepted connections.

use std::sync::Arc;

use agentenv::sandbox::vsock::{GuestConnection, ServicePort, VsockService, VsockServices};
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Echo {
    port: &'static str,
}

#[async_trait]
impl VsockService for Echo {
    async fn serve(&self, mut conn: GuestConnection) {
        metrics::counter!("e2e_service_connections_total", "port" => self.port).increment(1);
        let banner = format!("e2e:{}:{}\n", conn.sandbox_id, self.port);
        if conn.write_all(banner.as_bytes()).await.is_err() {
            return;
        }
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match conn.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if conn.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

struct Sink;

#[async_trait]
impl VsockService for Sink {
    async fn serve(&self, mut conn: GuestConnection) {
        metrics::counter!("e2e_service_connections_total", "port" => "5001").increment(1);
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match conn.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }
}

pub fn register_e2e_services() {
    let services = VsockServices::global();
    services.register(ServicePort::GitMirror, Arc::new(Echo { port: "5000" }));
    services.register(ServicePort::CacheProxy, Arc::new(Sink));
    services.register(ServicePort::HostServices, Arc::new(Echo { port: "5003" }));
}
