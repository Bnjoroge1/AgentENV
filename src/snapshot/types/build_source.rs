use serde::{Deserialize, Serialize};

use crate::types::SnapshotId;

/// How a template build was produced. Recorded when the build starts, since
/// the request cannot be reconstructed from the published snapshot later.
/// Sandboxes launched from the template, and snapshots captured from them,
/// inherit it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TemplateBuildSource {
    /// Built from an OCI image.
    Image {
        /// Registry-qualified reference the image resolved to.
        image_ref: String,
        /// `sha256:` manifest digest of the resolved image, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_digest: Option<String>,
        /// What the build ran. Absent on records written before recipes were kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe: Option<TemplateBuildRecipe>,
    },
    /// Built on top of another committed template snapshot.
    Template {
        template_id: SnapshotId,
        /// What the build ran. Absent on records written before recipes were kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe: Option<TemplateBuildRecipe>,
    },
    /// Built from a client-side Dockerfile through BuildKit. Build arguments
    /// are deliberately not recorded: they can carry secrets.
    Dockerfile {
        /// `sha256:` digest of the image BuildKit exported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_digest: Option<String>,
        /// `sha256:` digest of the Dockerfile content, as reported by the client.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dockerfile_digest: Option<String>,
    },
}

impl TemplateBuildSource {
    /// Attaches the recipe the build ran. A Dockerfile build keeps none: its
    /// context exists only on the client that ran it.
    pub(crate) fn with_recipe(self, recipe: TemplateBuildRecipe) -> Self {
        match self {
            Self::Image {
                image_ref,
                image_digest,
                ..
            } => Self::Image {
                image_ref,
                image_digest,
                recipe: Some(recipe),
            },
            Self::Template { template_id, .. } => Self::Template {
                template_id,
                recipe: Some(recipe),
            },
            dockerfile @ Self::Dockerfile { .. } => dockerfile,
        }
    }

    /// The recorded recipe. `None` for legacy records and Dockerfile builds.
    pub fn recipe(&self) -> Option<&TemplateBuildRecipe> {
        match self {
            Self::Image { recipe, .. } | Self::Template { recipe, .. } => recipe.as_ref(),
            Self::Dockerfile { .. } => None,
        }
    }
}

/// What a template build ran, in replayable form. A rebuild replays it under
/// the node's current default guest kernel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateBuildRecipe {
    /// Ordered build steps, as the build ran them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<RecordedBuildStep>,
    /// Startup override the build was given; `None` keeps the base's startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_cmd: Option<String>,
    /// Readiness override the build was given; `None` keeps the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_cmd: Option<String>,
    /// Names of the build arguments (`ARG` steps) the build used, in first-use
    /// order; `None` when it used none. Values are never recorded, so a
    /// rebuild must be given them again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_args: Option<Vec<String>>,
}

/// One recorded build step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedBuildStep {
    pub step: RecordedBuildStepKind,
    /// The client-visible step number, when one request step expanded into
    /// several. `None` when the step maps one-to-one onto its position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_step: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordedBuildStepKind {
    Run {
        cmd: String,
    },
    Env {
        key: String,
        value: String,
    },
    /// A build argument. Only its name is recorded.
    Arg {
        name: String,
    },
    Workdir {
        path: String,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_source_omits_unknown_digest_and_missing_recipe() {
        let source = TemplateBuildSource::Image {
            image_ref: "docker.io/library/ubuntu:24.04".to_string(),
            image_digest: None,
            recipe: None,
        };

        let json = serde_json::to_value(&source).unwrap();

        assert_eq!(
            json,
            serde_json::json!({
                "kind": "image",
                "image_ref": "docker.io/library/ubuntu:24.04",
            })
        );
        let restored: TemplateBuildSource = serde_json::from_value(json).unwrap();
        assert_eq!(restored, source);
    }

    #[test]
    fn legacy_records_without_a_recipe_load_with_none() {
        let template: TemplateBuildSource = serde_json::from_value(serde_json::json!({
            "kind": "template",
            "template_id": SnapshotId::generate().to_string(),
        }))
        .unwrap();

        assert!(template.recipe().is_none());
    }

    #[test]
    fn every_kind_round_trips() {
        let recipe = TemplateBuildRecipe {
            steps: vec![
                RecordedBuildStep {
                    step: RecordedBuildStepKind::Arg {
                        name: "TOKEN".to_string(),
                    },
                    source_step: Some(2),
                },
                RecordedBuildStep {
                    step: RecordedBuildStepKind::Run {
                        cmd: "make".to_string(),
                    },
                    source_step: None,
                },
            ],
            start_cmd: Some("serve".to_string()),
            ready_cmd: None,
            build_args: Some(vec!["TOKEN".to_string()]),
        };
        let sources = [
            TemplateBuildSource::Image {
                image_ref: "registry.example/base:v1".to_string(),
                image_digest: Some(format!("sha256:{}", "a".repeat(64))),
                recipe: Some(recipe.clone()),
            },
            TemplateBuildSource::Template {
                template_id: SnapshotId::generate(),
                recipe: Some(TemplateBuildRecipe::default()),
            },
            TemplateBuildSource::Dockerfile {
                image_digest: Some(format!("sha256:{}", "b".repeat(64))),
                dockerfile_digest: Some(format!("sha256:{}", "c".repeat(64))),
            },
        ];

        for source in sources {
            let json = serde_json::to_string(&source).unwrap();
            let restored: TemplateBuildSource = serde_json::from_str(&json).unwrap();
            assert_eq!(restored, source);
        }
    }

    #[test]
    fn recorded_arg_step_carries_only_its_name() {
        let source = TemplateBuildSource::Image {
            image_ref: "registry.example/base:v1".to_string(),
            image_digest: None,
            recipe: Some(TemplateBuildRecipe {
                steps: vec![RecordedBuildStep {
                    step: RecordedBuildStepKind::Arg {
                        name: "TOKEN".to_string(),
                    },
                    source_step: None,
                }],
                build_args: Some(vec!["TOKEN".to_string()]),
                ..TemplateBuildRecipe::default()
            }),
        };

        let json = serde_json::to_value(&source).unwrap();

        assert_eq!(json["recipe"]["steps"][0]["step"]["name"], "TOKEN");
        assert_eq!(json["recipe"]["build_args"], serde_json::json!(["TOKEN"]));
        assert_eq!(json["recipe"]["steps"][0]["step"].get("value"), None);
    }
}
