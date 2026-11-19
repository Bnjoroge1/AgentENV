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
    },
    /// Built on top of another committed template snapshot.
    Template { template_id: SnapshotId },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_source_omits_unknown_digest() {
        let source = TemplateBuildSource::Image {
            image_ref: "docker.io/library/ubuntu:24.04".to_string(),
            image_digest: None,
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
    fn every_kind_round_trips() {
        let sources = [
            TemplateBuildSource::Image {
                image_ref: "registry.example/base:v1".to_string(),
                image_digest: Some(format!("sha256:{}", "a".repeat(64))),
            },
            TemplateBuildSource::Template {
                template_id: SnapshotId::generate(),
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
}
