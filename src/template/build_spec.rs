use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{TemplateBuildError, TemplateBuildResult};
use crate::snapshot::{
    CommandContext, RecordedBuildStep, RecordedBuildStepKind, SnapshotAlias, TemplateBuildRecipe,
    TemplateBuildSource,
};
use crate::types::{ImageConfigs, SandboxResources};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum TemplateBuildRootfsBase {
    Ext4 {
        image_path: PathBuf,
    },
    Overlaybd {
        image_config_path: PathBuf,
        #[serde(default, skip_serializing_if = "ImageConfigs::is_empty")]
        image_configs: ImageConfigs,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct TemplateBuildStep {
    pub(crate) kind: TemplateBuildStepKind,
    /// 1-based position of the client-visible step this came from. The e2b
    /// front-end expands one request step (a multi-pair ENV/LABEL) into
    /// several internal steps, so failed-step reporting must not count
    /// internal positions. None: the step maps 1:1 to its position, which
    /// holds for every other front-end.
    pub(crate) source_step: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) enum TemplateBuildStepKind {
    Run {
        cmd: String,
    },
    Env {
        key: String,
        value: String,
    },
    /// A build argument. Visible to RUN steps while the build runs, but never
    /// exported into the template's runtime environment, so its value is not
    /// persisted with the template.
    Arg {
        key: String,
        value: String,
    },
    Workdir {
        path: PathBuf,
    },
    User {
        value: String,
    },
    ExposedPort {
        port: String,
    },
    Volume {
        path: String,
    },
    Label {
        key: String,
        value: String,
    },
}

impl TemplateBuildStep {
    pub(crate) fn run(cmd: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Run { cmd: cmd.into() },
        }
    }

    pub(crate) fn env(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Env {
                key: key.into(),
                value: value.into(),
            },
        }
    }

    pub(crate) fn arg(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Arg {
                key: key.into(),
                value: value.into(),
            },
        }
    }

    pub(crate) fn workdir(path: impl Into<PathBuf>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Workdir { path: path.into() },
        }
    }

    pub(crate) fn user(value: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::User {
                value: value.into(),
            },
        }
    }

    pub(crate) fn exposed_port(port: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::ExposedPort { port: port.into() },
        }
    }

    pub(crate) fn volume(path: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Volume { path: path.into() },
        }
    }

    pub(crate) fn label(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            source_step: None,
            kind: TemplateBuildStepKind::Label {
                key: key.into(),
                value: value.into(),
            },
        }
    }
}

#[derive(Clone, Debug, Default)]
/// Describes the desired template build independently from storage and runtime details.
pub struct TemplateBuildSpec {
    rootfs_base: Option<TemplateBuildRootfsBase>,
    steps: Vec<TemplateBuildStep>,
    alias: Option<String>,
    resources: Option<SandboxResources>,
    start_cmd: Option<String>,
    ready_cmd: Option<String>,
    startup_shell: Option<String>,
    base_context: Option<CommandContext>,
    /// How this build was produced. The published template keeps it.
    build_source: Option<TemplateBuildSource>,
    pub(crate) logger: super::logs::BuildLogger,
}

impl TemplateBuildSpec {
    pub(crate) fn with_logger(mut self, logger: super::logs::BuildLogger) -> Self {
        self.logger = logger;
        self
    }

    /// Creates an empty template build description.
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses an existing ext4 image as the rootfs base for a fresh build.
    pub fn from_existing_rootfs(mut self, path: impl Into<PathBuf>) -> Self {
        self.rootfs_base = Some(TemplateBuildRootfsBase::Ext4 {
            image_path: path.into(),
        });
        self
    }

    /// Uses local OverlayBD image config as the rootfs base for a fresh build.
    pub fn from_overlaybd_config(self, image_config_path: impl Into<PathBuf>) -> Self {
        self.with_resolved_overlaybd_image(image_config_path, ImageConfigs::new())
    }

    pub(crate) fn with_resolved_overlaybd_image(
        mut self,
        image_config_path: impl Into<PathBuf>,
        image_configs: ImageConfigs,
    ) -> Self {
        self.rootfs_base = Some(TemplateBuildRootfsBase::Overlaybd {
            image_config_path: image_config_path.into(),
            image_configs,
        });
        self
    }

    /// Appends a shell command build step.
    pub fn run(mut self, cmd: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::run(cmd));
        self
    }

    /// Appends an environment-variable build step.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::env(key, value));
        self
    }

    /// Appends a working-directory build step.
    pub fn workdir(mut self, path: impl Into<PathBuf>) -> Self {
        self.steps.push(TemplateBuildStep::workdir(path));
        self
    }

    pub fn user(mut self, value: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::user(value));
        self
    }

    pub fn exposed_port(mut self, port: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::exposed_port(port));
        self
    }

    pub fn volume(mut self, path: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::volume(path));
        self
    }

    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::label(key, value));
        self
    }

    /// Appends an `apt-get install` build step for the provided packages.
    pub fn apt<I, S>(mut self, packages: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let packages = packages
            .into_iter()
            .map(Into::into)
            .filter(|package: &String| !package.trim().is_empty())
            .collect::<Vec<_>>();

        if !packages.is_empty() {
            let cmd = format!(
                "DEBIAN_FRONTEND=noninteractive apt-get update && apt-get install -y --no-install-recommends {} && rm -rf /var/lib/apt/lists/*",
                packages.join(" ")
            );
            self.steps.push(TemplateBuildStep::run(cmd));
        }

        self
    }

    /// Sets the alias to claim when this template is published.
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    /// Overrides the default CPU and memory for the built template.
    pub fn resources(mut self, cpu_count: u32, memory_mib: u32) -> Self {
        self.resources = Some(SandboxResources {
            cpu_count,
            memory_mib,
            disk_size_mib: 0, // disk size is determined after build.
        });
        self
    }

    /// Sets the command that should be running when the template snapshot is captured.
    pub fn start_cmd(mut self, cmd: impl Into<String>) -> Self {
        let cmd = cmd.into();
        self.start_cmd = (!cmd.trim().is_empty()).then_some(cmd);
        self
    }

    /// Sets the readiness command to poll before capturing the template snapshot.
    pub fn ready_cmd(mut self, cmd: impl Into<String>) -> Self {
        let cmd = cmd.into();
        self.ready_cmd = (!cmd.trim().is_empty()).then_some(cmd);
        self
    }

    pub(crate) fn parsed_alias(&self) -> TemplateBuildResult<Option<SnapshotAlias>> {
        self.alias
            .as_deref()
            .map(|value| {
                SnapshotAlias::parse(value)
                    .map_err(|error| TemplateBuildError::invalid_input(error.to_string()))
            })
            .transpose()
    }

    pub(crate) fn rootfs_base_ref(&self) -> Option<&TemplateBuildRootfsBase> {
        self.rootfs_base.as_ref()
    }

    pub(crate) fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// Stamps the steps appended since `from` with the client step number
    /// they came from — see `TemplateBuildStep::source_step`.
    pub(crate) fn stamp_source_steps(mut self, from: usize, source_step: usize) -> Self {
        for step in &mut self.steps[from..] {
            step.source_step = Some(source_step);
        }
        self
    }

    pub(crate) fn steps(&self) -> &[TemplateBuildStep] {
        &self.steps
    }

    pub(crate) fn resources_ref(&self) -> Option<&SandboxResources> {
        self.resources.as_ref()
    }

    pub(crate) fn start_cmd_ref(&self) -> Option<&str> {
        self.start_cmd.as_deref()
    }

    pub(crate) fn ready_cmd_ref(&self) -> Option<&str> {
        self.ready_cmd.as_deref()
    }

    pub(crate) fn with_startup_shell(mut self, shell: &str) -> Self {
        self.startup_shell = Some(shell.to_owned());
        self
    }

    pub(crate) fn startup_shell(&self) -> Option<&str> {
        self.startup_shell.as_deref()
    }

    pub(crate) fn with_base_context(mut self, context: CommandContext) -> Self {
        self.base_context = Some(context);
        self
    }

    pub(crate) fn base_context_ref(&self) -> Option<&CommandContext> {
        self.base_context.as_ref()
    }

    /// Records how this build was produced; the published template keeps it.
    pub(crate) fn with_build_source(mut self, source: TemplateBuildSource) -> Self {
        self.build_source = Some(source);
        self
    }

    pub(crate) fn overrides_startup(&self) -> bool {
        self.start_cmd.is_some() || self.ready_cmd.is_some()
    }

    /// Appends a build-argument step. See [`TemplateBuildStepKind::Arg`].
    pub fn arg(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.steps.push(TemplateBuildStep::arg(key, value));
        self
    }

    /// The build source to publish with this build: the identity given to
    /// `with_build_source`, plus the recipe the steps describe.
    pub(crate) fn recorded_build_source(&self) -> Option<TemplateBuildSource> {
        let recipe = TemplateBuildRecipe {
            steps: self.steps.iter().map(RecordedBuildStep::from).collect(),
            start_cmd: self.start_cmd.clone(),
            ready_cmd: self.ready_cmd.clone(),
            build_args: build_arg_names(&self.steps),
        };
        self.build_source
            .clone()
            .map(|source| source.with_recipe(recipe))
    }

    /// Replays a recorded recipe. Every build argument needs its value again,
    /// because recipes never hold values.
    pub(crate) fn with_recorded_recipe(
        mut self,
        recipe: &TemplateBuildRecipe,
        build_args: &HashMap<String, String>,
    ) -> TemplateBuildResult<Self> {
        for recorded in &recipe.steps {
            let kind = match &recorded.step {
                RecordedBuildStepKind::Run { cmd } => {
                    TemplateBuildStepKind::Run { cmd: cmd.clone() }
                }
                RecordedBuildStepKind::Env { key, value } => TemplateBuildStepKind::Env {
                    key: key.clone(),
                    value: value.clone(),
                },
                RecordedBuildStepKind::Arg { name } => {
                    let value = build_args.get(name).ok_or_else(|| {
                        TemplateBuildError::invalid_input(format!(
                            "build argument {name} needs a value to rebuild this template"
                        ))
                    })?;
                    TemplateBuildStepKind::Arg {
                        key: name.clone(),
                        value: value.clone(),
                    }
                }
                RecordedBuildStepKind::Workdir { path } => TemplateBuildStepKind::Workdir {
                    path: PathBuf::from(path),
                },
                RecordedBuildStepKind::User { value } => TemplateBuildStepKind::User {
                    value: value.clone(),
                },
                RecordedBuildStepKind::ExposedPort { port } => {
                    TemplateBuildStepKind::ExposedPort { port: port.clone() }
                }
                RecordedBuildStepKind::Volume { path } => {
                    TemplateBuildStepKind::Volume { path: path.clone() }
                }
                RecordedBuildStepKind::Label { key, value } => TemplateBuildStepKind::Label {
                    key: key.clone(),
                    value: value.clone(),
                },
            };
            self.steps.push(TemplateBuildStep {
                kind,
                source_step: recorded.source_step,
            });
        }
        self.start_cmd = recipe.start_cmd.clone();
        self.ready_cmd = recipe.ready_cmd.clone();
        Ok(self)
    }
}

impl From<&TemplateBuildStep> for RecordedBuildStep {
    fn from(step: &TemplateBuildStep) -> Self {
        let kind = match &step.kind {
            TemplateBuildStepKind::Run { cmd } => RecordedBuildStepKind::Run { cmd: cmd.clone() },
            TemplateBuildStepKind::Env { key, value } => RecordedBuildStepKind::Env {
                key: key.clone(),
                value: value.clone(),
            },
            // Only the name is recorded: the value can be a secret, and a
            // rebuild is given it again.
            TemplateBuildStepKind::Arg { key, .. } => {
                RecordedBuildStepKind::Arg { name: key.clone() }
            }
            TemplateBuildStepKind::Workdir { path } => RecordedBuildStepKind::Workdir {
                path: path.to_string_lossy().into_owned(),
            },
            TemplateBuildStepKind::User { value } => RecordedBuildStepKind::User {
                value: value.clone(),
            },
            TemplateBuildStepKind::ExposedPort { port } => {
                RecordedBuildStepKind::ExposedPort { port: port.clone() }
            }
            TemplateBuildStepKind::Volume { path } => {
                RecordedBuildStepKind::Volume { path: path.clone() }
            }
            TemplateBuildStepKind::Label { key, value } => RecordedBuildStepKind::Label {
                key: key.clone(),
                value: value.clone(),
            },
        };
        Self {
            step: kind,
            source_step: step.source_step,
        }
    }
}

/// Names of the build arguments the steps use, in first-use order, or `None`
/// when no step is a build argument.
fn build_arg_names(steps: &[TemplateBuildStep]) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for step in steps {
        if let TemplateBuildStepKind::Arg { key, .. } = &step.kind {
            if !names.contains(key) {
                names.push(key.clone());
            }
        }
    }
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn getters_preserve_build_description() {
        let config = TemplateBuildSpec::new()
            .from_existing_rootfs("/tmp/rootfs.ext4")
            .alias("demo")
            .resources(2, 256)
            .start_cmd("echo start")
            .ready_cmd("echo ready")
            .run("echo hi");

        assert!(config.rootfs_base_ref().is_some());
        assert_eq!(
            config
                .parsed_alias()
                .expect("alias should parse")
                .as_ref()
                .map(ToString::to_string),
            Some("demo".to_string())
        );
        assert_eq!(
            config.resources_ref().map(|r| (r.cpu_count, r.memory_mib)),
            Some((2, 256))
        );
        assert_eq!(config.steps().len(), 1);
        assert_eq!(config.start_cmd_ref(), Some("echo start"));
        assert_eq!(config.ready_cmd_ref(), Some("echo ready"));
    }

    #[test]
    fn empty_startup_commands_are_ignored() {
        let config = TemplateBuildSpec::new().start_cmd("  ").ready_cmd("");

        assert_eq!(config.start_cmd_ref(), None);
        assert_eq!(config.ready_cmd_ref(), None);
        assert!(!config.overrides_startup());
    }

    #[test]
    fn recorded_source_names_build_arguments_and_never_their_values() {
        let spec = TemplateBuildSpec::new()
            .with_build_source(TemplateBuildSource::Image {
                image_ref: "registry.example/base:v1".to_string(),
                image_digest: None,
                recipe: None,
            })
            .arg("TOKEN", "hunter2")
            .env("MODE", "release")
            .arg("TOKEN", "hunter2")
            .run("make install")
            .start_cmd("serve");

        let source = spec.recorded_build_source().expect("build source");
        let json = serde_json::to_string(&source).unwrap();
        let recipe = source.recipe().expect("recipe");

        assert!(
            !json.contains("hunter2"),
            "build argument value persisted: {json}"
        );
        assert_eq!(recipe.build_args, Some(vec!["TOKEN".to_string()]));
        assert_eq!(recipe.steps.len(), 4);
        assert_eq!(recipe.start_cmd.as_deref(), Some("serve"));
    }

    #[test]
    fn recorded_recipe_replays_with_supplied_build_argument_values() {
        let identity = TemplateBuildSource::Template {
            template_id: crate::types::SnapshotId::generate(),
            recipe: None,
        };
        let original = TemplateBuildSpec::new()
            .with_build_source(identity.clone())
            .arg("TOKEN", "hunter2")
            .run("echo $TOKEN")
            .workdir("/srv")
            .exposed_port("8080");
        let recipe = original
            .recorded_build_source()
            .expect("build source")
            .recipe()
            .expect("recipe")
            .clone();
        let supplied = HashMap::from([("TOKEN".to_string(), "rotated".to_string())]);

        let replayed = TemplateBuildSpec::new()
            .with_build_source(identity)
            .with_recorded_recipe(&recipe, &supplied)
            .expect("replay");

        assert!(matches!(
            &replayed.steps()[0].kind,
            TemplateBuildStepKind::Arg { value, .. } if value == "rotated"
        ));
        assert_eq!(
            replayed.recorded_build_source().unwrap().recipe(),
            Some(&recipe)
        );
    }

    #[test]
    fn replaying_a_recipe_needs_a_value_for_every_build_argument() {
        let recipe = TemplateBuildRecipe {
            steps: vec![RecordedBuildStep {
                step: RecordedBuildStepKind::Arg {
                    name: "TOKEN".to_string(),
                },
                source_step: None,
            }],
            build_args: Some(vec!["TOKEN".to_string()]),
            ..TemplateBuildRecipe::default()
        };

        let error = TemplateBuildSpec::new()
            .with_recorded_recipe(&recipe, &HashMap::new())
            .unwrap_err();

        assert!(
            matches!(&error, TemplateBuildError::InvalidInput { reason } if reason.contains("TOKEN")),
            "{error:?}"
        );
    }
}
