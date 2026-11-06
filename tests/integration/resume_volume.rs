//! Focused KVM integration test: resume a paused sandbox with a volume mount
//! bound into one of its reserved Firecracker drive slots.
//!
//! Ignored by default because it needs `/dev/kvm`, ublk, the pulled rootfs
//! image, and envd dependencies. Run it on a Linux host with:
//!
//! ```sh
//! cargo test --test integration -- --ignored resume_paused_sandbox
//! ```

use crate::common;

use agentenv::cfg::ConfigManager;
use agentenv::sandbox::{
    ExtraDrive, FirecrackerPausedState, FirecrackerSandbox, FirecrackerSandboxFactory,
    PausedSandboxState, SandboxBackend, SandboxBackendFactory, SandboxExecutor,
    SandboxLaunchConfig,
};
use agentenv::types::SandboxId;
use agentenv::volume::{VolumeManager, VolumeMode};

use anyhow::{Context, Result};
use envd::process::{process_event, ProcessClient, ProcessConfig, StartRequest, StartResponse};
use futures::StreamExt;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::time::{timeout, Duration};
use tonic::Request;
use uuid::Uuid;

const TEST_TIMEOUT: Duration = Duration::from_secs(300);
const VOLUME_MOUNT_PATH: &str = "/cache";
const VOLUME_SIZE_MB: u64 = 512;
const PRE_PAUSE_MARKER_PATH: &str = "/workspace/marker";
const TEST_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

#[tokio::test]
#[ignore = "requires KVM, ublk, envd deps, and the default rootfs image"]
async fn resume_paused_sandbox_attaches_volume_to_reserved_slot() -> Result<()> {
    common::setup().await;
    timeout(TEST_TIMEOUT, async {
        let root = tempdir()?;
        let (_, _, repository) = common::snapshot_test_parts(root.path());
        let volume_manager =
            VolumeManager::open_with_repository(root.path().join("volumes"), repository).await?;

        let mut sandbox = FirecrackerSandbox::new(common::default_sandbox_config()?)?;
        sandbox.start().await?;
        run_guest_concrete(
            &sandbox,
            &format!("echo pre-pause > {PRE_PAUSE_MARKER_PATH}"),
        )
        .await?;

        // Pause with no volumes attached: the reserved slots stay placeholders.
        let paused = sandbox.pause().await?;

        // The volume itself is independent storage created before the resume.
        let sandbox_id = SandboxId::new();
        let volume = volume_manager
            .create(
                format!("resume-slot-{}", Uuid::now_v7()),
                VolumeMode::Exclusive,
                None,
                None,
                VOLUME_SIZE_MB,
            )
            .await?;
        volume_manager
            .reserve(&volume.id, &sandbox_id.to_string())
            .await?;
        let volume = volume_manager.materialize_backing(&volume.id).await?;
        let drive = ExtraDrive::try_new_volume(
            volume.id.clone(),
            volume
                .backing_image_config
                .clone()
                .expect("volume must expose a backing image config"),
            false,
            PathBuf::from(VOLUME_MOUNT_PATH),
            volume.size_mb * 1024 * 1024,
            Some(volume_manager.data_dir(&volume.id)),
        )?;

        let factory = FirecrackerSandboxFactory::new();
        let launch_config = resume_launch_config(sandbox_id, vec![drive.clone()]);
        let paused_state: Arc<dyn PausedSandboxState> =
            Arc::new(FirecrackerPausedState::new(paused.clone()));
        let mut resumed =
            factory.build_from_paused_state(sandbox_id, paused_state.as_ref(), launch_config)?;
        resumed.start().await?;

        // The pre-pause memory state is restored and the volume is mounted.
        let marker = run_guest(resumed.as_ref(), &format!("cat {PRE_PAUSE_MARKER_PATH}")).await?;
        assert_eq!(marker.trim(), "pre-pause");
        run_guest(
            resumed.as_ref(),
            &format!("echo volume-write > {VOLUME_MOUNT_PATH}/marker"),
        )
        .await?;
        let marker =
            run_guest(resumed.as_ref(), &format!("cat {VOLUME_MOUNT_PATH}/marker")).await?;
        assert_eq!(marker.trim(), "volume-write");

        // Pause again: the writable volume commits its upper into the volume's
        // own data directory, so the next resume still sees the write.
        let paused = resumed.pause(None).await?;
        let volume_data_dir = volume_manager.data_dir(&volume.id);
        assert!(
            volume_data_dir
                .read_dir()
                .map(|entries| entries.count() > 0)
                .unwrap_or(false),
            "pausing with an attached volume must commit into {}",
            volume_data_dir.display()
        );
        resumed.stop().await?;

        let launch_config = resume_launch_config(sandbox_id, Vec::new());
        let paused_state = paused
            .downcast_ref::<FirecrackerPausedState>()
            .context("paused state must be a Firecracker paused state")?;
        let paused_state: Arc<dyn PausedSandboxState> = Arc::new(FirecrackerPausedState::new(
            paused_state.snapshot_config().clone(),
        ));
        let mut restored =
            factory.build_from_paused_state(sandbox_id, paused_state.as_ref(), launch_config)?;
        restored.start().await?;
        let marker = run_guest(
            restored.as_ref(),
            &format!("cat {VOLUME_MOUNT_PATH}/marker"),
        )
        .await?;
        assert_eq!(marker.trim(), "volume-write");

        restored.stop().await?;
        volume_manager
            .replace_owner_for(
                &sandbox_id.to_string(),
                None,
                std::slice::from_ref(&volume.id),
            )
            .await?;
        Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("test timed out"))?
}

fn resume_launch_config(sandbox_id: SandboxId, drives: Vec<ExtraDrive>) -> SandboxLaunchConfig {
    SandboxLaunchConfig {
        sandbox_id,
        snapshot_id: "resume-volume-test".to_string(),
        extra_drives: drives,
        ..SandboxLaunchConfig::default()
    }
}

/// Runs a guest command through the concrete sandbox's executor.
async fn run_guest_concrete(sandbox: &FirecrackerSandbox, command: &str) -> Result<String> {
    let output = sandbox.run_command("sh", &["-lc", command]).await?;
    anyhow::ensure!(
        output.exit_code == 0,
        "guest command `{command}` failed with {}: {}",
        output.exit_code,
        output.stderr
    );
    Ok(output.stdout)
}

/// Runs a guest command through envd by host interaction IP, which is the only
/// execution path available for a `Box<dyn SandboxBackend>`.
async fn run_guest(sandbox: &dyn SandboxBackend, command: &str) -> Result<String> {
    let ip = sandbox
        .host_interaction_ip()
        .context("sandbox has no host interaction IP after resume")?;
    let port = ConfigManager::global_config().tools.control_plane_port;
    let mut client = ProcessClient::connect(&format!("http://{ip}:{port}"), None)
        .await
        .context("connect to envd process service")?;
    let mut stream = client
        .start(Request::new(StartRequest {
            process: Some(ProcessConfig {
                cmd: "sh".to_string(),
                args: vec!["-lc".to_string(), command.to_string()],
                envs: std::collections::HashMap::new(),
                cwd: None,
            }),
            pty: None,
            tag: None,
            stdin: Some(false),
        }))
        .await
        .context("start guest process via envd")?
        .into_inner();

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = None;
    let collect = async {
        while let Some(response) = stream.next().await {
            let response: StartResponse = response.context("envd process stream error")?;
            let Some(event) = response.event.and_then(|event| event.event) else {
                continue;
            };
            match event {
                process_event::Event::Data(data) => match data.output {
                    Some(process_event::data_event::Output::Stdout(bytes)) => {
                        stdout.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    Some(process_event::data_event::Output::Stderr(bytes)) => {
                        stderr.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    _ => {}
                },
                process_event::Event::End(end) => {
                    exit_code = Some(end.exit_code);
                }
                _ => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    timeout(TEST_COMMAND_TIMEOUT, collect)
        .await
        .with_context(|| format!("guest command `{command}` timed out"))??;

    anyhow::ensure!(
        exit_code == Some(0),
        "guest command `{command}` failed with {exit_code:?}: {stderr}"
    );
    Ok(stdout)
}
