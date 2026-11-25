use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;

use agentenv::api::{server, ApiImpl};
use agentenv::api_key::ApiKey;
use agentenv::identity::NodeIdentity;
use agentenv::image::ImageResolver;
use agentenv::observability::{ObservabilityReporter, ObservabilityService};
use agentenv::orchestrator::Orchestrator;
use agentenv::overlaybd::OverlaybdP2pRuntime;
use agentenv::sandbox::{FirecrackerPool, FirecrackerSandboxFactory, UblkDeviceManager};
use agentenv::snapshot::SnapshotManager;
use agentenv::template::TemplateBuilder;
use agentenv::volume::{VolumeEviction, VolumeLimits, VolumeManager};
use axum::serve::ListenerExt;
use clap::Parser;
use tokio::sync::oneshot;
use tracing::{info, warn};

#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

// jemalloc tuning: purge dirty/muzzy pages after 1s instead of the default
// 10s, and do the purging on a background thread (the `background_threads`
// cargo feature is already enabled). Burst allocations (RocksDB opens, image
// resolution, template builds) otherwise linger as retained RSS long after
// the burst is over.
#[used]
#[allow(non_upper_case_globals)]
#[export_name = "malloc_conf"]
pub static malloc_conf: &[u8] = b"dirty_decay_ms:1000,muzzy_decay_ms:1000,background_thread:true\0";

#[derive(Debug, Parser)]
#[command(name = "agentenv server")]
struct ServerCli {
    /// Run setup/provisioning only, then exit.
    #[arg(long)]
    setup_only: bool,

    /// Provision machine-wide KVM, ublk, and networking prerequisites.
    #[arg(long, conflicts_with = "setup_only")]
    setup_host: bool,

    /// Account that will run AENV after host provisioning.
    #[arg(long, default_value = "aenv", requires = "setup_host")]
    runtime_user: String,

    /// Runtime service group; owns AENV state and receives ublk device access.
    #[arg(long, default_value = "aenv", requires = "setup_host")]
    runtime_group: String,

    /// Path to config file (same as AENV_CONFIG_PATH).
    #[arg(long)]
    config: Option<std::path::PathBuf>,

    /// Sandbox backend to use: `firecracker` (default) or `mock` for
    /// load/chaos testing without real VMs. Mock mode also requires
    /// `AGENTENV_ALLOW_MOCK_BACKEND=1`.
    #[arg(long, default_value = "firecracker", value_parser = ["firecracker", "mock"])]
    backend: String,

    /// JSON chaos policy file; only used with `--backend mock`. See
    /// `src/sandbox/mock.rs` (`ChaosPolicy`) for the schema.
    #[arg(long)]
    chaos_policy: Option<std::path::PathBuf>,
}

/// The OTLP trace exporter when `[observability.tracing]` is enabled.
fn trace_exporter(
    config: &agentenv::cfg::AppConfig,
) -> anyhow::Result<Option<agentenv_observability::otel::TraceExporter>> {
    let tracing = &config.observability.tracing;
    if !tracing.enabled {
        return Ok(None);
    }
    // `/etc/machine-id` is the OpenTelemetry `host.id` on Linux.
    let host_id = std::fs::read_to_string("/etc/machine-id")
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .or_else(|| config.node_identity.node_id.clone());
    agentenv_observability::otel::TraceExporter::otlp(&tracing.settings(host_id)).map(Some)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = ServerCli::parse();
    let config_manager = if let Some(config_path) = cli.config.as_deref() {
        agentenv::cfg::ConfigManager::init_global_from_path(config_path)?
    } else {
        agentenv::cfg::ConfigManager::init_global()?
    };
    let config = config_manager.config();

    // Held until the process exits so the final batch of spans is flushed.
    let traces = trace_exporter(config)?;
    agentenv::logging::init(traces.as_ref());
    agentenv_observability::init_prometheus_recorder()?;

    if cli.setup_only {
        agentenv::setup::ensure_provisioning(config).await?;
        info!(target: "agentenv", "dependency setup complete (setup-only mode)");
        return Ok(());
    }

    if cli.setup_host {
        agentenv::setup::ensure_host(config, &cli.runtime_user, &cli.runtime_group)?;
        info!(target: "agentenv", "host setup complete");
        return Ok(());
    }

    // Mock mode skips host-level provisioning entirely — no KVM, no ublk, no
    // capability checks. Same HTTP surface, fake backends. It is a load/chaos
    // testing tool, not a production backend, so it requires an explicit
    // acknowledgement in addition to the flag.
    let is_mock = cli.backend == "mock";
    if is_mock && std::env::var("AGENTENV_ALLOW_MOCK_BACKEND").ok().as_deref() != Some("1") {
        anyhow::bail!(
            "--backend mock runs the fake sandbox backend used for load/chaos testing; \
             set AGENTENV_ALLOW_MOCK_BACKEND=1 to enable it"
        );
    }
    if !is_mock && cli.chaos_policy.is_some() {
        anyhow::bail!("--chaos-policy requires --backend mock");
    }
    if !is_mock {
        agentenv::privileges::require_runtime_capabilities()?;
        agentenv::privileges::clear_ambient_capabilities()?;
    } else {
        info!(target: "agentenv", "running with mock sandbox backend; host provisioning skipped");
    }

    // Register guest-to-host forwarders during startup, before the API can
    // launch a sandbox and bind its per-sandbox vsock listeners.
    let forward_services = agentenv::sandbox::vsock::register_forward_services(&config.vsock);
    if !forward_services.is_empty() {
        let services: Vec<_> = forward_services.iter().map(|port| port.name()).collect();
        info!(target: "agentenv", services = ?services, "vsock host-service forwarders registered");
    }

    let api_key = ApiKey::resolve(config)?;

    let addr = std::env::var("API_ADDR").unwrap_or_else(|_| "0.0.0.0:8000".to_string());
    if is_mock {
        warn!(
            target: "agentenv",
            addr = %addr,
            "MOCK SANDBOX BACKEND ENABLED: no VMs are created and sandbox state is synthetic; \
             this server is for load/chaos testing only, not production"
        );
    }
    let identity = NodeIdentity::from_config(&config.node_identity);
    let p2p_transport = agentenv::p2p::transport_from_config(config, &identity).await?;
    let p2p_local_endpoint = p2p_transport.local_endpoint();
    agentenv::image::initialize_image_cache_p2p_transport(Arc::clone(&p2p_transport));
    let overlaybd_p2p =
        OverlaybdP2pRuntime::start_from_app_config(config, Arc::clone(&p2p_transport)).await;

    if !is_mock {
        agentenv::setup::ensure_environment(config, overlaybd_p2p.read_facade_address()).await?;

        // Initialize the global ublk device manager (spawns daemon if configured).
        UblkDeviceManager::init_global_from_config_with_p2p_publish_url(
            config,
            overlaybd_p2p.publish_address(),
        )
        .await?;

        // Reconcile managed drive metadata with the dm-thin pool before accepting
        // traffic. A drive failure must not take down unrelated sandbox features:
        // drive endpoints fail closed per request when the manager is unavailable.
        if config.drive.enabled() {
            match agentenv::drive::DriveManager::global() {
                Ok(manager) => match manager.reconcile().await {
                    Ok(_) => {
                        info!(target: "agentenv", "managed drive reconciliation complete");
                    }
                    Err(error) => {
                        warn!(
                            target: "agentenv",
                            error = %error.detail(),
                            "managed drive reconciliation failed; drive operations will fail closed"
                        );
                    }
                },
                Err(error) => {
                    // The public API text stays sanitized; the operator needs the
                    // actual cause here, otherwise the node is silently unusable.
                    warn!(
                        target: "agentenv",
                        error = %error.detail(),
                        "managed drives are configured but unavailable; drive operations will fail closed"
                    );
                }
            }
        }

        if let Err(err) = FirecrackerPool::prime(std::time::Duration::from_secs(10)).await {
            warn!(target: "agentenv", error = %err, "firecracker pool prime failed; continuing startup");
        }
    }

    let snapshot_p2p_transport = config
        .snapshot
        .p2p_enabled
        .then(|| Arc::clone(&p2p_transport));
    let snapshot_manager = Arc::new(
        SnapshotManager::new(snapshot_p2p_transport)?.with_publisher_node_id(identity.id.clone()),
    );
    let cluster_cpu_arc: Arc<RwLock<Option<String>>> = Arc::new(RwLock::new(None));
    let template_builder = Arc::new(TemplateBuilder::with_cpu_config(Arc::clone(
        &cluster_cpu_arc,
    )));
    let image_resolver = ImageResolver::new(config).with_repository(snapshot_manager.repository());
    let volume_manager = Arc::new(
        VolumeManager::open_with_repository_and_limits(
            config.home_path.join("volumes/catalog"),
            snapshot_manager.repository(),
            VolumeLimits {
                max_size_mb: config.volume.max_size_mb,
                max_mounts: config.volume.max_volume_count,
                eviction: VolumeEviction {
                    max_local_data_bytes: config.volume.max_local_data_bytes,
                    interval: std::time::Duration::from_secs(
                        config.volume.local_eviction_interval_secs.max(1),
                    ),
                },
            },
        )
        .await?,
    );
    let pending_publisher = Arc::clone(&volume_manager);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        loop {
            ticker.tick().await;
            pending_publisher.publish_pending_publications().await;
        }
    });
    let factory: Arc<dyn agentenv::sandbox::SandboxBackendFactory> = if is_mock {
        let behavior = Arc::new(agentenv::sandbox::MockBehavior::new());
        if let Some(path) = cli.chaos_policy.as_ref() {
            let json = std::fs::read_to_string(path)
                .with_context(|| format!("read chaos policy {}", path.display()))?;
            let policy = agentenv::sandbox::ChaosPolicy::from_json(&json)
                .with_context(|| format!("parse chaos policy {}", path.display()))?;
            behavior.set_policy(Arc::new(policy));
            info!(target: "agentenv", policy = %path.display(), "chaos policy active");
        }
        Arc::new(agentenv::sandbox::MockBackendFactory::with_behavior(
            behavior,
        )) as Arc<dyn agentenv::sandbox::SandboxBackendFactory>
    } else {
        Arc::new(FirecrackerSandboxFactory::with_cpu_config(Arc::clone(
            &cluster_cpu_arc,
        ))) as Arc<dyn agentenv::sandbox::SandboxBackendFactory>
    };
    let orchestrator = Orchestrator::with_file_backed_store_factory_and_volumes(
        factory,
        Arc::clone(&volume_manager),
    )
    .await?;

    // Mock mode needs at least one resolvable template — `create` resolves
    // `templateID` to a snapshot alias via the repository. Seed a mock
    // manifest under the `bench-mock` alias so `POST /sandboxes` works
    // without a prior `aenv pull`.
    if is_mock {
        if snapshot_manager.get("bench-mock").await?.is_some() {
            info!(target: "agentenv", alias = "bench-mock", "reusing existing mock template");
        } else {
            let artifacts_root = config.home_path.join("mock-snap-artifacts");
            match std::fs::remove_dir_all(&artifacts_root) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "remove stale mock snapshot artifacts {}",
                            artifacts_root.display()
                        )
                    });
                }
            }
            let (_, _, manifest) =
                agentenv::snapshot::mock::write_mock_built_artifacts(&artifacts_root)
                    .context("write mock snapshot artifacts")?;
            let metadata = agentenv::snapshot::SnapshotPublishMetadata {
                build_source: None,
                id: agentenv::snapshot::SnapshotId::generate(),
                alias: Some(
                    agentenv::snapshot::SnapshotAlias::parse("bench-mock")
                        .context("parse mock template alias")?,
                ),
                source: agentenv::snapshot::SnapshotPublishSource::Template,
                context: agentenv::snapshot::CommandContext::default(),
                startup: None,
                resources: agentenv::types::SandboxResources::default(),
                runtime_versions: agentenv::snapshot::SnapshotRuntimeVersions {
                    kernel_deps_version: None,
                    kernel_image_digest: None,
                    kernel_version: "mock".into(),
                    firecracker_version: "mock".into(),
                    envd_version: "mock".into(),
                    tools_drive_version: "mock".into(),
                    vsock_relay: false,
                },
                virtualization_mode: config.virtualization_mode,
                image_configs: agentenv::types::ImageConfigs::new(),
                volume_snapshots: Vec::new(),
                custom_extension_params: None,
            };
            snapshot_manager
                .publish(metadata, manifest, None)
                .await
                .context("publish mock template snapshot")?;
            info!(target: "agentenv", alias = "bench-mock", "mock template seeded");
        }
    }
    let observability_config = &config.observability;
    let observability = if observability_config.enabled {
        Some(Arc::new(
            ObservabilityService::new(
                identity,
                Arc::clone(&orchestrator),
                config.resolved_cpu_template_helper(),
                cluster_cpu_arc,
            )
            .await,
        ))
    } else {
        None
    };
    let mut reporter = if let Some(service) = observability.as_ref() {
        let mut reporter = ObservabilityReporter::new(
            Arc::clone(service),
            &observability_config.scheduler_report,
            &config.cluster,
            p2p_local_endpoint,
        )?;
        if let Some(inner) = reporter.as_mut() {
            inner.start();
        }
        reporter
    } else {
        None
    };

    // Records of asynchronous creates and resumes outlive a restart; any that
    // was in flight comes back failed, because its work died with the process.
    let operations = Arc::new(
        agentenv::operation::OperationRegistry::open(config.home_path.join("sandbox-operations"))
            .await?,
    );
    let api_impl = Arc::new(
        ApiImpl::new(
            Arc::clone(&orchestrator),
            Arc::clone(&snapshot_manager),
            template_builder,
            Arc::new(image_resolver),
            volume_manager,
            observability,
            config.sandbox_proxy.domains.clone(),
            api_key,
        )
        .with_operations(Arc::clone(&operations)),
    );
    if let Err(error) = api_impl.recover_image_builds().await {
        warn!(error = %format_args!("{error:#}"), "build recovery unavailable; will retry after startup");
    }
    // A restart killed any publication this node was running, and nothing
    // resumes it: fail those records so polls stop waiting. Other nodes'
    // in-flight publications are left alone via their stored publisher id.
    if let Err(error) = snapshot_manager.fail_interrupted_publications().await {
        warn!(error = %format_args!("{error:#}"), "snapshot publication recovery failed; stale records may stay in publishing");
    }
    let app = server::new(Arc::clone(&api_impl));
    let shutdown_orchestrator = Arc::clone(&orchestrator);
    let shutdown_operations = Arc::clone(&operations);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();

    // envd streams a command's lifecycle as a burst of tiny Connect-RPC frames.
    // With Nagle left on, the frame after the first one waits for the client's
    // delayed ACK, adding a ~40ms floor to every short-lived command.
    // Tokio's `TcpListener::bind` uses backlog 1024, which overflows under a
    // burst of concurrent connects (measured: 14k ListenOverflows at 10k
    // concurrent clients, each costing a SYN retransmit). Re-issue `listen`
    // with a deeper accept queue; the kernel caps it at net.core.somaxconn.
    // `listen` on an already-listening socket updates the backlog.
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let rc = unsafe { libc::listen(listener.as_raw_fd(), 65_535) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            warn!(target: "agentenv", error = %err, "failed to raise TCP accept backlog; keeping the default");
        }
    }
    let listener = listener.tap_io(|stream| {
        if let Err(err) = stream.set_nodelay(true) {
            warn!(target: "agentenv", error = %err, "failed to set TCP_NODELAY on incoming connection");
        }
    });
    info!(target: "agentenv", addr = %addr, "API server listening");
    let build_cleanup = api_impl.start_image_build_cleanup();

    let shutdown_cleanup = tokio::spawn(async move {
        if let Ok(()) = shutdown_rx.await {
            // Close operation records before orchestrator shutdown waits for
            // creates to leave transitional states. Otherwise that wait can
            // let an in-flight create finish successfully and persist `running`.
            shutdown_operations.fail_in_flight().await;
            // in-flight ones (bounded): their manifests still land instead
            // of being canceled, while this shutdown cannot hang on
            // dying-daemon RPC timeouts.
            agentenv::snapshot::drain_startup_manifest_tasks(std::time::Duration::from_secs(15))
                .await;
            build_cleanup.abort();
            let _ = build_cleanup.await;
            if let Some(mut handle) = reporter.take() {
                info!(target: "agentenv", "stopping observability reporter before process exit");
                if let Err(err) = handle.shutdown().await {
                    warn!(target: "agentenv", error = %err, "error occurred while shutting down observability reporter");
                }
            }
            info!(target: "agentenv", "stopping sandboxes before process exit");
            if let Err(err) = shutdown_orchestrator.shutdown().await {
                warn!(target: "agentenv", error = %err, "error occurred while shutting down orchestrator");
            }
            if let Some(pool) = FirecrackerPool::global() {
                info!(target: "agentenv", "shutting down firecracker pool");
                if let Err(err) = pool.shutdown().await {
                    warn!(target: "agentenv", error = %err, "error occurred while shutting down firecracker pool");
                }
            }
            if !is_mock {
                info!(target: "agentenv", "shutting down ublk daemon");
                if let Err(err) = UblkDeviceManager::global().shutdown_daemon().await {
                    warn!(target: "agentenv", error = %err, "error occurred while shutting down ublk daemon");
                }
            }
            info!(target: "agentenv", "shutting down overlaybd p2p runtime");
            if let Err(err) = overlaybd_p2p.shutdown().await {
                warn!(target: "agentenv", error = %err, "error occurred while shutting down overlaybd p2p runtime");
            }
            info!(target: "agentenv", "shutting down p2p transport");
            if let Err(err) = p2p_transport.shutdown().await {
                warn!(target: "agentenv", error = %err, "error occurred while shutting down p2p transport");
            }
        }
    });

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(());
        })
        .await?;

    shutdown_cleanup.await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!(target: "agentenv", "received Ctrl+C, starting graceful shutdown");
        }
        _ = terminate => {
            info!(target: "agentenv", "received SIGTERM, starting graceful shutdown");
        }
    }
}
