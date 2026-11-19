use agentenv_http_server::models;
use agentenv_http_server::types::Nullable;

use crate::cfg::{AppConfig, ConfigManager};
use crate::sandbox::kernel_is_default;
use crate::snapshot::{SnapshotAlias, SnapshotId, SnapshotRecord, TemplateBuildSource};
use crate::template::TemplateBuildSpec;
use crate::types::SandboxResources;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TemplateBuildStartBaseSource {
    DefaultImage,
    Image(String),
    Template(SnapshotAlias),
}

fn resolve_resources(
    body: &models::TemplateBuildRequestV3,
) -> std::result::Result<SandboxResources, models::Error> {
    let config = ConfigManager::global_config();
    let cpu_count = body.cpu_count.unwrap_or(config.machine.vcpu_count);
    let memory_mib = body.memory_mb.unwrap_or(config.machine.mem_size_mib);
    if cpu_count == 0 || memory_mib == 0 {
        return Err(models::Error::new(
            400,
            "cpuCount and memoryMB must be greater than 0".to_string(),
        ));
    }
    Ok(SandboxResources {
        cpu_count,
        memory_mib,
        disk_size_mib: 0,
    })
}

pub(super) fn template_build_record_from_v3_request(
    body: &models::TemplateBuildRequestV3,
    id: SnapshotId,
    alias: &str,
) -> Result<SnapshotRecord, models::Error> {
    if alias.contains(':') {
        return Err(models::Error::new(
            400,
            "template name tags are not supported yet".to_string(),
        ));
    }
    if body.tags.as_ref().is_some_and(|tags| !tags.is_empty()) {
        return Err(models::Error::new(
            400,
            "template tags are not supported yet".to_string(),
        ));
    }

    let alias =
        SnapshotAlias::parse(alias).map_err(|err| models::Error::new(400, err.to_string()))?;
    let resources = resolve_resources(body)?;

    Ok(SnapshotRecord::template_waiting(id, Some(alias), resources))
}

pub(super) fn template_build_spec_from_start_request(
    body: &models::TemplateBuildStartV2,
    alias: Option<&SnapshotAlias>,
    resources: SandboxResources,
) -> Result<TemplateBuildSpec, models::Error> {
    let mut spec = TemplateBuildSpec::new().resources(resources.cpu_count, resources.memory_mib);
    if let Some(alias) = alias {
        spec = spec.alias(alias.to_string());
    }
    if let Some(start_cmd) = body.start_cmd.as_ref() {
        spec = spec.start_cmd(start_cmd.clone());
    }
    if let Some(ready_cmd) = body.ready_cmd.as_ref() {
        spec = spec.ready_cmd(ready_cmd.clone());
    }

    for (index, step) in body.steps.as_deref().unwrap_or_default().iter().enumerate() {
        let appended_from = spec.step_count();
        spec = apply_e2b_template_step(spec, step)?;
        spec = spec.stamp_source_steps(appended_from, index + 1);
    }

    Ok(spec)
}

pub(super) fn template_registry_auth(
    body: &models::TemplateBuildStartV2,
) -> Result<Option<crate::image::oci_image::RegistryAuth>, models::Error> {
    use crate::image::oci_image::RegistryAuth;
    let Some(registry) = body.from_image_registry.as_ref() else {
        return Ok(None);
    };
    if body
        .from_image
        .as_deref()
        .is_none_or(|image| image.trim().is_empty())
        || body
            .from_template
            .as_deref()
            .is_some_and(|template| !template.trim().is_empty())
    {
        return Err(models::Error::new(
            400,
            "fromImageRegistry requires fromImage and cannot be used with fromTemplate".into(),
        ));
    }
    let auth = match registry {
        models::FromImageRegistry::GeneralRegistry(value) => RegistryAuth::General {
            username: value.username.clone(),
            password: value.password.clone(),
        },
        models::FromImageRegistry::GcpRegistry(value) => RegistryAuth::Gcp {
            service_account_json: value.service_account_json.clone(),
        },
        models::FromImageRegistry::AwsRegistry(value) => RegistryAuth::Aws {
            access_key_id: value.aws_access_key_id.clone(),
            secret_access_key: value.aws_secret_access_key.clone(),
            region: value.aws_region.clone(),
        },
    };
    auth.validate()
        .map_err(|error| models::Error::new(400, error.to_string()))?;
    Ok(Some(auth))
}

pub(super) fn template_build_start_base_source(
    body: &models::TemplateBuildStartV2,
) -> Result<TemplateBuildStartBaseSource, models::Error> {
    let from_image = body
        .from_image
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let from_template = body
        .from_template
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    match (from_image, from_template) {
        (Some(_), Some(_)) => Err(models::Error::new(
            400,
            "cannot specify both fromImage and fromTemplate".to_string(),
        )),
        (Some(image), None) => Ok(TemplateBuildStartBaseSource::Image(image.to_string())),
        (None, Some(template)) => SnapshotAlias::parse(template)
            .map(TemplateBuildStartBaseSource::Template)
            .map_err(|err| models::Error::new(400, err.to_string())),
        (None, None) => Ok(TemplateBuildStartBaseSource::DefaultImage),
    }
}

/// Kernel identity and build source of a committed record, in API shape.
///
/// Each field is serialized as `null` when unknown, so "not recorded" (legacy
/// records, builds still running) reads differently from a field the server
/// does not return. `kernel_is_default` is unknown when the recorded identity
/// cannot be compared with the node's default kernel.
pub(super) struct RecordIdentity {
    pub kernel_version: Option<Nullable<String>>,
    pub kernel_deps_version: Option<Nullable<String>>,
    pub kernel_image_digest: Option<Nullable<String>>,
    pub kernel_is_default: Option<Nullable<bool>>,
    pub build_source: Option<Nullable<models::TemplateBuildSourceInfo>>,
}

impl RecordIdentity {
    pub(super) fn of(record: &SnapshotRecord, config: &AppConfig) -> Self {
        let committed = record.committed.as_ref();
        let versions = committed.map(|committed| &committed.runtime_versions);
        Self {
            kernel_version: Some(nullable(
                versions.and_then(|versions| known_version(&versions.kernel_version)),
            )),
            kernel_deps_version: Some(nullable(
                versions.and_then(|versions| known_text(versions.kernel_deps_version.as_deref())),
            )),
            kernel_image_digest: Some(nullable(
                versions.and_then(|versions| known_text(versions.kernel_image_digest.as_deref())),
            )),
            kernel_is_default: Some(nullable(
                versions.and_then(|versions| kernel_is_default(config, versions)),
            )),
            build_source: Some(nullable(
                committed
                    .and_then(|committed| committed.build_source.as_ref())
                    .map(models::TemplateBuildSourceInfo::from),
            )),
        }
    }
}

fn nullable<T>(value: Option<T>) -> Nullable<T> {
    value.map_or(Nullable::Null, Nullable::Present)
}

/// A recorded value, or `None` when it is blank.
fn known_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The recorded guest release, or `None` for the placeholder stored when the
/// release could not be determined.
fn known_version(value: &str) -> Option<String> {
    known_text(Some(value)).filter(|value| value != "unknown")
}

impl From<&TemplateBuildSource> for models::TemplateBuildSourceInfo {
    fn from(source: &TemplateBuildSource) -> Self {
        match source {
            TemplateBuildSource::Image {
                image_ref,
                image_digest,
                ..
            } => {
                let mut info = Self::new("image".to_string());
                info.image_ref = Some(image_ref.clone());
                info.image_digest = image_digest.clone();
                info
            }
            TemplateBuildSource::Template { template_id, .. } => {
                let mut info = Self::new("template".to_string());
                info.base_template_id = Some(template_id.to_string());
                info
            }
            TemplateBuildSource::Dockerfile {
                image_digest,
                dockerfile_digest,
            } => {
                let mut info = Self::new("dockerfile".to_string());
                info.image_digest = image_digest.clone();
                info.dockerfile_digest = dockerfile_digest.clone();
                info
            }
        }
    }
}

fn apply_e2b_template_step(
    mut spec: TemplateBuildSpec,
    step: &models::TemplateStep,
) -> Result<TemplateBuildSpec, models::Error> {
    if step
        .files_hash
        .as_ref()
        .is_some_and(|hash| !hash.trim().is_empty())
    {
        return Err(models::Error::new(
            400,
            "template build filesHash/COPY support is not implemented yet".to_string(),
        ));
    }

    let args = step.args.as_deref().unwrap_or_default();
    match step.r_type.to_ascii_uppercase().as_str() {
        "RUN" => {
            let Some(cmd) = args.first().filter(|cmd| !cmd.trim().is_empty()) else {
                return Err(models::Error::new(
                    400,
                    "RUN template step requires a command argument".to_string(),
                ));
            };
            spec = spec.run(cmd.clone());
        }
        "ENV" | "ARG" => {
            if args.is_empty() || !args.len().is_multiple_of(2) {
                return Err(models::Error::new(
                    400,
                    format!("{} template step requires key/value arguments", step.r_type),
                ));
            }
            for pair in args.chunks(2) {
                let key = pair[0].trim();
                if key.is_empty() {
                    return Err(models::Error::new(
                        400,
                        format!("{} template step requires a non-empty key", step.r_type),
                    ));
                }
                spec = if step.r_type.eq_ignore_ascii_case("ARG") {
                    spec.arg(key.to_string(), pair[1].clone())
                } else {
                    spec.env(key.to_string(), pair[1].clone())
                };
            }
        }
        "WORKDIR" => {
            let Some(path) = args.first().filter(|path| !path.trim().is_empty()) else {
                return Err(models::Error::new(
                    400,
                    "WORKDIR template step requires a path argument".to_string(),
                ));
            };
            spec = spec.workdir(path.clone());
        }
        "USER" => {
            let Some(value) = args.first().filter(|v| !v.trim().is_empty()) else {
                return Err(models::Error::new(
                    400,
                    "USER step requires a value".to_string(),
                ));
            };
            spec = spec.user(value.clone());
        }
        "EXPOSE" => {
            let Some(port) = args.first().filter(|p| !p.trim().is_empty()) else {
                return Err(models::Error::new(
                    400,
                    "EXPOSE step requires a port argument".to_string(),
                ));
            };
            spec = spec.exposed_port(port.clone());
        }
        "VOLUME" => {
            let Some(path) = args.first().filter(|p| !p.trim().is_empty()) else {
                return Err(models::Error::new(
                    400,
                    "VOLUME step requires a path argument".to_string(),
                ));
            };
            spec = spec.volume(path.clone());
        }
        "LABEL" => {
            if args.len() < 2 || !args.len().is_multiple_of(2) {
                return Err(models::Error::new(
                    400,
                    "LABEL step requires key/value arguments".to_string(),
                ));
            }
            for pair in args.chunks(2) {
                let key = pair[0].trim();
                if key.is_empty() {
                    return Err(models::Error::new(
                        400,
                        "LABEL step requires a non-empty key".to_string(),
                    ));
                }
                spec = spec.label(key.to_string(), pair[1].clone());
            }
        }
        "COPY" | "ADD" => {
            return Err(models::Error::new(
                400,
                format!("{} template steps are not supported yet", step.r_type),
            ));
        }
        other => {
            return Err(models::Error::new(
                400,
                format!("template step type {other} is not supported"),
            ));
        }
    }

    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::{
        template_build_spec_from_start_request, template_build_start_base_source,
        template_registry_auth, RecordIdentity, TemplateBuildStartBaseSource,
    };
    use crate::cfg::AppConfig;
    use crate::snapshot::{
        CommittedSnapshot, SnapshotId, SnapshotRecord, SnapshotRuntimeVersions, TemplateBuildSource,
    };
    use crate::types::SandboxResources;
    use agentenv_http_server::models;
    use agentenv_http_server::types::Nullable;

    #[test]
    fn expanded_env_pairs_share_their_client_step_number() {
        let mut body = models::TemplateBuildStartV2::new();
        body.steps = Some(vec![
            models::TemplateStep {
                r_type: "ENV".to_string(),
                args: Some(vec![
                    "A".to_string(),
                    "1".to_string(),
                    "B".to_string(),
                    "2".to_string(),
                ]),
                files_hash: None,
                force: None,
            },
            models::TemplateStep {
                r_type: "RUN".to_string(),
                args: Some(vec!["false".to_string()]),
                files_hash: None,
                force: None,
            },
        ]);
        let spec = template_build_spec_from_start_request(&body, None, SandboxResources::default())
            .expect("spec should parse");
        let sources: Vec<Option<usize>> =
            spec.steps().iter().map(|step| step.source_step).collect();
        // One ENV request with two pairs expands to two internal steps; both
        // must report as client step 1, and the RUN as client step 2.
        assert_eq!(sources, vec![Some(1), Some(1), Some(2)]);
    }

    #[test]
    fn start_base_source_defaults_when_not_specified() {
        let body = models::TemplateBuildStartV2::new();
        let source = template_build_start_base_source(&body).expect("source should parse");
        assert_eq!(source, TemplateBuildStartBaseSource::DefaultImage);
    }

    #[test]
    fn start_base_source_rejects_image_and_template_together() {
        let mut body = models::TemplateBuildStartV2::new();
        body.from_image = Some("ubuntu:24.04".to_string());
        body.from_template = Some("base-template".to_string());

        let err = template_build_start_base_source(&body).expect_err("source should fail");
        assert_eq!(err.code, 400);
        assert_eq!(
            err.message,
            "cannot specify both fromImage and fromTemplate"
        );
    }

    #[test]
    fn start_base_source_parses_template_alias() {
        let mut body = models::TemplateBuildStartV2::new();
        body.from_template = Some("base-template".to_string());

        let source = template_build_start_base_source(&body).expect("source should parse");
        assert_eq!(
            source,
            TemplateBuildStartBaseSource::Template(
                crate::snapshot::SnapshotAlias::parse("base-template").expect("alias should parse")
            )
        );
    }
    #[test]
    fn registry_auth_wire_types_round_trip_and_validate() {
        for registry in [
            serde_json::json!({"type":"registry", "username":"reader", "password":"secret"}),
            serde_json::json!({"type":"aws", "awsAccessKeyId":"key", "awsSecretAccessKey":"secret", "awsRegion":"us-east-1"}),
            serde_json::json!({"type":"gcp", "serviceAccountJson":"{\"type\":\"service_account\"}"}),
        ] {
            let request = serde_json::json!({"fromImage":"registry.example/team/base:v1", "fromImageRegistry":registry});
            let body: models::TemplateBuildStartV2 =
                serde_json::from_value(request.clone()).unwrap();
            assert!(template_registry_auth(&body).unwrap().is_some());
            assert_eq!(serde_json::to_value(body).unwrap(), request);
        }
    }

    #[test]
    fn registry_auth_rejects_invalid_sources_and_credentials() {
        for source in [
            serde_json::json!({}),
            serde_json::json!({"fromImage":" "}),
            serde_json::json!({"fromTemplate":"base"}),
        ] {
            let mut request = source;
            request["fromImageRegistry"] =
                serde_json::json!({"type":"registry", "username":"reader", "password":"secret"});
            let body = serde_json::from_value(request).unwrap();
            assert_eq!(template_registry_auth(&body).err().unwrap().code, 400);
        }
        for registry in [
            serde_json::json!({"type":"registry", "username":"reader", "password":""}),
            serde_json::json!({"type":"aws", "awsAccessKeyId":"key", "awsSecretAccessKey":"secret", "awsRegion":"bad/region"}),
            serde_json::json!({"type":"gcp", "serviceAccountJson":"not-json-secret"}),
        ] {
            let body = serde_json::from_value(serde_json::json!({"fromImage":"registry.example/base", "fromImageRegistry":registry})).unwrap();
            let error = template_registry_auth(&body).err().unwrap();
            assert_eq!(error.code, 400);
            assert!(!error.message.contains("secret"));
        }
        for registry in [
            serde_json::json!({"type":"unknown", "username":"reader", "password":"secret"}),
            serde_json::json!({"username":"reader", "password":"secret"}),
            serde_json::json!({"type":"registry", "username":"reader"}),
        ] {
            assert!(serde_json::from_value::<models::TemplateBuildStartV2>(serde_json::json!({"fromImage":"registry.example/base", "fromImageRegistry":registry})).is_err());
        }
        assert!(template_registry_auth(&models::TemplateBuildStartV2::new())
            .unwrap()
            .is_none());
    }

    fn node(deps: &std::path::Path) -> AppConfig {
        let mut config = AppConfig {
            deps_path: deps.to_path_buf(),
            ..AppConfig::default()
        };
        config.kernel.version = Some("6.18.0-preloop3".to_string());
        config
    }

    fn committed_with_identity() -> CommittedSnapshot {
        let mut committed = CommittedSnapshot::mock();
        committed.runtime_versions = SnapshotRuntimeVersions::new(
            "6.18.0-preloop3".to_string(),
            "1.16.1".to_string(),
            "0.2.0".to_string(),
            "0.1.0".to_string(),
        )
        .with_kernel_identity(
            Some("6.18.0-preloop3".to_string()),
            Some(format!("sha256:{}", "a".repeat(64))),
        );
        committed.build_source = Some(TemplateBuildSource::Image {
            image_ref: "docker.io/library/ubuntu:24.04".to_string(),
            image_digest: Some(format!("sha256:{}", "b".repeat(64))),
            recipe: None,
        });
        committed
    }

    #[test]
    fn record_identity_reports_recorded_kernel_and_build_source() {
        let deps = tempfile::tempdir().unwrap();
        let record = SnapshotRecord::mock_ready(committed_with_identity());

        let identity = RecordIdentity::of(&record, &node(deps.path()));

        assert_eq!(
            identity.kernel_version,
            Some(Nullable::Present("6.18.0-preloop3".to_string()))
        );
        assert_eq!(
            identity.kernel_deps_version,
            Some(Nullable::Present("6.18.0-preloop3".to_string()))
        );
        assert_eq!(
            identity.kernel_image_digest,
            Some(Nullable::Present(format!("sha256:{}", "a".repeat(64))))
        );
        // The node's default image is absent, so the matching key decides.
        assert_eq!(identity.kernel_is_default, Some(Nullable::Present(true)));
        let Some(Nullable::Present(source)) = identity.build_source else {
            panic!("build source should be reported");
        };
        assert_eq!(source.kind, "image");
        assert_eq!(
            source.image_ref.as_deref(),
            Some("docker.io/library/ubuntu:24.04")
        );
        assert_eq!(
            source.image_digest,
            Some(format!("sha256:{}", "b".repeat(64)))
        );
    }

    #[test]
    fn record_identity_is_null_when_nothing_was_recorded() {
        let deps = tempfile::tempdir().unwrap();
        let config = node(deps.path());
        let mut legacy = CommittedSnapshot::mock();
        legacy.runtime_versions.kernel_version = "unknown".to_string();
        let identities = [
            RecordIdentity::of(&SnapshotRecord::mock_ready(legacy), &config),
            RecordIdentity::of(
                &SnapshotRecord::template_waiting(
                    SnapshotId::generate(),
                    None,
                    SandboxResources::default(),
                ),
                &config,
            ),
        ];

        for identity in identities {
            assert_eq!(identity.kernel_version, Some(Nullable::Null));
            assert_eq!(identity.kernel_deps_version, Some(Nullable::Null));
            assert_eq!(identity.kernel_image_digest, Some(Nullable::Null));
            assert_eq!(identity.kernel_is_default, Some(Nullable::Null));
            assert_eq!(identity.build_source, Some(Nullable::Null));
        }
    }

    #[test]
    fn template_json_reports_recorded_kernel_identity_and_build_source() {
        let template =
            models::Template::from(SnapshotRecord::mock_ready(committed_with_identity()));

        let serialized = serde_json::to_value(template).unwrap();

        assert_eq!(serialized["kernelVersion"], "6.18.0-preloop3");
        assert_eq!(
            serialized["kernelImageDigest"],
            format!("sha256:{}", "a".repeat(64))
        );
        assert_eq!(serialized["buildSource"]["kind"], "image");
        assert_eq!(
            serialized["buildSource"]["imageRef"],
            "docker.io/library/ubuntu:24.04"
        );
    }

    #[test]
    fn template_json_reports_unknown_kernel_identity_as_null() {
        let mut legacy = CommittedSnapshot::mock();
        legacy.runtime_versions.kernel_version = "unknown".to_string();
        let template = models::Template::from(SnapshotRecord::mock_ready(legacy));

        let serialized = serde_json::to_value(template).unwrap();

        for field in [
            "kernelVersion",
            "kernelDepsVersion",
            "kernelImageDigest",
            "kernelIsDefault",
            "buildSource",
        ] {
            assert_eq!(serialized[field], serde_json::Value::Null, "{field}");
        }
    }
}
