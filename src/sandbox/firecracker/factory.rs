//! Factory for creating FirecrackerSandbox instances.
//!
//! This module implements the [`FirecrackerSandboxFactory`] which creates instances of [`FirecrackerSandbox`] by
//! reading configuration from the global [`ConfigManager`]. It also handles
//! launches from committed snapshots and resumes from snapshot configs.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use serde_json::Value;

use super::config::{FirecrackerSandboxConfig, FirecrackerSnapshotConfig};
use super::sandbox::{FirecrackerPausedState, FirecrackerSandbox};
use crate::cfg::ConfigManager;
use crate::sandbox::backend::{PausedSandboxState, SandboxBackend, SandboxBackendFactory};
use crate::sandbox::{FreshSandboxBuildSpec, OverlaybdConfig, SandboxLaunchConfig, UblkConfig};
use crate::snapshot::RunnableSnapshot;
use crate::types::SandboxId;

pub struct FirecrackerSandboxFactory {
    cpu_config_arc: Option<Arc<RwLock<Option<String>>>>,
}

impl FirecrackerSandboxFactory {
    pub fn new() -> Self {
        Self {
            cpu_config_arc: None,
        }
    }

    pub fn with_cpu_config(arc: Arc<RwLock<Option<String>>>) -> Self {
        Self {
            cpu_config_arc: Some(arc),
        }
    }
}

impl Default for FirecrackerSandboxFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl FirecrackerSandboxFactory {
    /// Build the backend for a paused-state resume after checking the runtime
    /// that produced the VM state.
    ///
    /// The runtime check is passed in so the paused-resume wiring (including
    /// the reseal opt-out below) can be tested without a real Firecracker
    /// executable; the production caller passes [`super::runtime::resolve`].
    fn paused_state_sandbox_with(
        &self,
        sandbox_id: SandboxId,
        state: &dyn PausedSandboxState,
        launch_config: &SandboxLaunchConfig,
        resolve_runtime: impl FnOnce(&FirecrackerSnapshotConfig) -> Result<()>,
    ) -> Result<FirecrackerSandbox> {
        let paused_state = state
            .downcast_ref::<FirecrackerPausedState>()
            .context("The provided PausedSandboxState is not a Firecracker paused state")?;
        // Fail before constructing a runtime handle: failed-launch stop cleanup
        // must not release a paused sandbox's retained managed-drive leases.
        resolve_runtime(paused_state.snapshot_config())?;
        let mut launch_config = launch_config.clone();
        launch_config.sandbox_id = sandbox_id;
        let mut sandbox = FirecrackerSandbox::from_paused_state(
            paused_state.snapshot_config().clone(),
            &launch_config,
        )?;
        // Continue the paused sandbox's usage counters instead of restarting
        // them at zero: a pause/resume cycle must not erase billable usage.
        sandbox.restore_usage_checkpoint(paused_state.usage());
        // Resuming a paused sandbox continues the same VM: its CRNG state,
        // machine-id and boot_id are already its own, so nothing is resealed.
        Ok(sandbox.without_clone_reseal())
    }
}

fn filter_extra_boot_args(
    extra_boot_args: Option<&str>,
    allowed_prefixes: &[String],
) -> Option<String> {
    let extra_boot_args = extra_boot_args?.trim();
    if extra_boot_args.is_empty() {
        return None;
    }

    let filtered: Vec<&str> = extra_boot_args
        .split_whitespace()
        .filter(|arg| is_allowed_extra_boot_arg(arg, allowed_prefixes))
        .collect();

    (!filtered.is_empty()).then(|| filtered.join(" "))
}

fn is_allowed_extra_boot_arg(arg: &str, allowed_prefixes: &[String]) -> bool {
    let is_valid_char =
        |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '+' | '=');
    if arg.is_empty() || !arg.chars().all(is_valid_char) {
        return false;
    }

    allowed_prefixes
        .iter()
        .filter(|prefix| !prefix.is_empty())
        .any(|prefix| arg.starts_with(prefix))
}

impl SandboxBackendFactory for FirecrackerSandboxFactory {
    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let user_image_config = OverlaybdConfig {
            image_config_path: build_spec.image_config_path,
            read_only: false,
            runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
        };
        let mut config =
            FirecrackerSandboxConfig::from_global_config_with_user_image(user_image_config)?;
        let (rootfs_image_config_path, rootfs_read_only, runtime_upper_mode) = {
            let rootfs_image_config = config
                .common
                .rootfs_image_config
                .as_ref()
                .context("fresh sandbox rootfs image config is missing")?;
            (
                rootfs_image_config.image_config_path.clone(),
                rootfs_image_config.read_only,
                rootfs_image_config.runtime_upper_mode,
            )
        };
        config.common.ublk_config = Some(UblkConfig::overlaybd_with_runtime_upper_mode(
            rootfs_image_config_path,
            rootfs_read_only,
            runtime_upper_mode,
        ));
        config.vcpu_count = build_spec.resources.cpu_count;
        config.mem_size_mib = build_spec.resources.memory_mib;
        config.common.rootfs_virtual_size = if build_spec.resources.disk_size_mib == 0 {
            None
        } else {
            Some(
                u64::from(build_spec.resources.disk_size_mib)
                    .checked_mul(1024 * 1024)
                    .context("requested rootfs size overflows bytes")?,
            )
        };
        config.common.extra_drives = build_spec.extra_drives;
        let allowed_extra_boot_args_prefixes = ConfigManager::global_config()
            .firecracker
            .allowed_extra_boot_args_prefixes
            .as_deref()
            .unwrap_or_default();
        if let Some(extra_boot_args) = filter_extra_boot_args(
            build_spec.extra_boot_args.as_deref(),
            allowed_extra_boot_args_prefixes,
        ) {
            config.boot_args = Some(match config.boot_args.take() {
                Some(existing) => format!("{existing} {extra_boot_args}"),
                None => extra_boot_args,
            });
        }
        config.common.cpu_config_json = self
            .cpu_config_arc
            .as_ref()
            .and_then(|arc| arc.read().unwrap().clone());
        config.common.env_vars = (!build_spec.context.env_vars.is_empty())
            .then_some(build_spec.context.env_vars.clone());
        config.common.default_workdir = Some(build_spec.context.workdir.clone());
        config.common.default_user = build_spec.context.user.clone();
        let config = config.apply_launch_config(&launch_config);
        let sandbox = FirecrackerSandbox::new_with_id(config, launch_config.sandbox_id)?;
        Ok(Box::new(sandbox))
    }

    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let sandbox = FirecrackerSandbox::from_snapshot(snapshot, &launch_config)?;
        Ok(Box::new(sandbox))
    }

    fn decode_paused_state(
        &self,
        artifact_root: PathBuf,
        state: Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        Ok(Arc::new(FirecrackerPausedState::decode(
            artifact_root,
            state,
        )?))
    }

    fn build_from_paused_state(
        &self,
        sandbox_id: SandboxId,
        state: &dyn PausedSandboxState,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        let sandbox =
            self.paused_state_sandbox_with(sandbox_id, state, &launch_config, |snapshot_config| {
                super::runtime::resolve(
                    ConfigManager::global_config(),
                    snapshot_config.common.firecracker_runtime.as_ref(),
                    true,
                )
                .map(|_| ())
            })?;
        Ok(Box::new(sandbox))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::sandbox::reseal::ResealMode;
    use crate::sandbox::{PausedSandboxState, RuntimeArtifactSet};

    #[derive(Debug)]
    struct WrongPausedState;

    impl PausedSandboxState for WrongPausedState {
        fn encode(&self) -> Result<Value> {
            Ok(Value::Null)
        }

        fn runtime_artifacts(&self) -> RuntimeArtifactSet {
            RuntimeArtifactSet::empty()
        }
    }

    #[test]
    fn filter_extra_boot_args_keeps_only_allowed_prefixes() {
        let prefixes = vec!["agentenv-custom.".to_string(), "agentenv.safe=".to_string()];

        assert_eq!(
            filter_extra_boot_args(
                Some("agentenv-custom.foo=bar debug agentenv.safe=1 root=/dev/vda"),
                &prefixes,
            ),
            Some("agentenv-custom.foo=bar agentenv.safe=1".to_string())
        );
    }

    #[test]
    fn filter_extra_boot_args_drops_when_no_prefix_matches() {
        let prefixes = vec!["agentenv-custom.".to_string()];

        assert_eq!(
            filter_extra_boot_args(Some("debug panic=1"), &prefixes),
            None
        );
        assert_eq!(
            filter_extra_boot_args(Some("agentenv-custom.foo=bar"), &[]),
            None
        );
    }

    #[test]
    fn filter_extra_boot_args_drops_invalid_chars() {
        let prefixes = vec!["agentenv-custom.".to_string()];

        assert_eq!(
            filter_extra_boot_args(
                Some(
                    "agentenv-custom.flag agentenv-custom.bad_char=a:b agentenv-custom.good=azAZ09_-./+= agentenv-custom.base64=YWJjZA==/+",
                ),
                &prefixes,
            ),
            Some(
                "agentenv-custom.flag agentenv-custom.good=azAZ09_-./+= agentenv-custom.base64=YWJjZA==/+"
                    .to_string()
            )
        );
    }

    #[test]
    fn build_from_paused_state_rejects_wrong_snapshot_type() {
        let factory = FirecrackerSandboxFactory::new();
        let state: Arc<dyn PausedSandboxState> = Arc::new(WrongPausedState);

        let launch_config = SandboxLaunchConfig::new(SandboxId::new(), String::new());
        match factory.build_from_paused_state(SandboxId::new(), state.as_ref(), launch_config) {
            Ok(_) => panic!("wrong snapshot type should fail"),
            Err(err) => assert!(err.to_string().contains("not a Firecracker paused state")),
        }
    }

    #[test]
    fn paused_state_resume_opts_out_of_clone_reseal_through_the_factory() -> Result<()> {
        // The production factory (not a direct `without_clone_reseal()` call)
        // must mark a paused-state resume Skip: deleting that call would
        // reseal a VM that is only continuing its own state.
        let factory = FirecrackerSandboxFactory::new();
        let snapshot = FirecrackerSnapshotConfig {
            common: FirecrackerSandboxConfig::new(
                "firecracker".into(),
                "vmlinux.bin".into(),
                "0.1.0".to_string(),
                "user-image.json".into(),
            )
            .common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };
        let state: Arc<dyn PausedSandboxState> = Arc::new(FirecrackerPausedState::new(snapshot));

        let mut runtime_checked = false;
        let launch_config = SandboxLaunchConfig::new(SandboxId::new(), String::new());
        let sandbox = factory.paused_state_sandbox_with(
            launch_config.sandbox_id,
            state.as_ref(),
            &launch_config,
            |_| {
                runtime_checked = true;
                Ok(())
            },
        )?;

        assert!(runtime_checked, "the runtime is checked before the build");
        assert_eq!(sandbox.reseal_mode(), ResealMode::Skip);
        assert!(
            !sandbox.reseal_mode().required(true),
            "a paused resume must never reseal"
        );
        Ok(())
    }
}
