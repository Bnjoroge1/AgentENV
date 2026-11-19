//! `POST /templates/{templateID}/rebuild`: replays a template's recorded build
//! under the node's current default guest kernel and moves the template name
//! onto the replacement.
//!
//! Every refusal is decided before anything is written. The replacement is
//! published unnamed and takes the name in one `replace_template_alias` step,
//! after it has finished, so a failed rebuild leaves the name on the build it
//! replaces. Build-argument values come from the request and are never stored.

use std::collections::HashMap;
use std::sync::Arc;

use agentenv_http_server::models;
use futures::FutureExt;
use tracing::{info, info_span, warn, Instrument};

use super::template::{
    handle_v2_pipeline_error, resolve_template_rootfs_image, template_build_status,
};
use super::ApiImpl;
use crate::cfg::{AppConfig, ConfigManager};
use crate::image::oci_image::image_ref_with_digest;
use crate::repository::RepositoryError;
use crate::sandbox::kernel_is_default;
use crate::snapshot::{
    RunnableSnapshot, SnapshotAlias, SnapshotId, SnapshotManager, SnapshotRecord, SnapshotSource,
    TemplateBuildErrorReason, TemplateBuildRecipe, TemplateBuildSource, TemplateBuildStatus,
};
use crate::template::TemplateBuildSpec;
use crate::types::{ImageConfigs, SandboxId, SandboxResources};

/// Longest chain of superseded builds followed from a base template. Each
/// rebuild adds one link, so a longer chain means corrupt records.
const MAX_SUPERSESSION_HOPS: usize = 64;

/// What a rebuild starts from.
enum RebuildBase {
    /// The recorded base image, pinned to its recorded digest when known.
    Image {
        image_ref: String,
        image_digest: Option<String>,
    },
    /// The newest build of the recorded base template.
    Template(Arc<RunnableSnapshot>),
}

/// A rebuild that passed every refusal. Nothing has been written for it yet.
struct RebuildPlan {
    alias: SnapshotAlias,
    base: RebuildBase,
    recipe: TemplateBuildRecipe,
    build_args: HashMap<String, String>,
    resources: SandboxResources,
}

impl ApiImpl {
    /// Starts a rebuild of the template named by `reference`, an ID or a name.
    pub(super) async fn rebuild_template(
        &self,
        reference: &str,
        build_args: HashMap<String, String>,
    ) -> Result<models::TemplateRequestResponseV3, models::Error> {
        let record = self
            .snapshot_manager
            .get(reference)
            .await
            .map_err(|err| Self::snapshot_manager_error(&err))?
            .ok_or_else(|| Self::error(404, format!("template {reference} not found")))?;
        let plan = self
            .plan_template_rebuild(
                reference,
                &record,
                &build_args,
                ConfigManager::global_config(),
            )
            .await?;

        let new_id = SnapshotId::generate();
        let alias = plan.alias.clone();
        let (id, name) = (new_id.to_string(), alias.to_string());
        self.snapshot_manager
            .create(SnapshotRecord::template_waiting(
                new_id.clone(),
                None,
                plan.resources,
            ))
            .await
            .map_err(|err| Self::repository_error(&err))?;
        if let Err(err) = self.snapshot_manager.try_start_build(&new_id).await {
            // Nothing else owns the pending record, so drop it rather than leave
            // an unnamed waiting template in the listings.
            if let Err(cleanup) = self.snapshot_manager.delete(new_id.to_string()).await {
                warn!(build_id = %new_id, error = %cleanup, "failed to remove the pending rebuild record");
            }
            return Err(match err {
                RepositoryError::SnapshotNotFound { .. } => {
                    Self::error(404, "template rebuild not found")
                }
                other => Self::repository_error(&other),
            });
        }

        let logs = self
            .build_logs
            .start(new_id.clone(), self.snapshot_manager.repository());
        let sandbox_id = SandboxId::parse_str(&new_id.to_string()).expect("build ID is a UUID");
        self.orchestrator.register_template_build(sandbox_id).await;
        let api = self.clone();
        let old_id = record.id.clone();
        tokio::spawn(async move {
            let span = info_span!("template_rebuild", build_id = %new_id, template = %alias);
            async move {
                info!(build_id = %new_id, previous_build = %old_id, "template rebuild started");
                let built = std::panic::AssertUnwindSafe(api.build_replacement(
                    plan,
                    &new_id,
                    logs.logger.clone(),
                ))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    Err(TemplateBuildErrorReason::new(
                        "template rebuild worker panicked",
                    ))
                });
                match commit_rebuild(&api.snapshot_manager, built, &old_id, &new_id, &alias).await
                {
                    Ok(()) => info!(build_id = %new_id, "template rebuild completed"),
                    Err(reason) => {
                        warn!(build_id = %new_id, reason = %reason.message, "template rebuild failed");
                        if let Err(error) = api
                            .snapshot_manager
                            .mark_build_error(&new_id, reason)
                            .await
                        {
                            warn!(build_id = %new_id, %error, "failed to record template rebuild failure");
                        }
                    }
                }
                if let Err(error) = logs.finish().await {
                    warn!(build_id = %new_id, %error, "failed to persist final build logs");
                }
                api.orchestrator.unregister_template_build(sandbox_id).await;
            }
            .instrument(span)
            .await;
        });

        Ok(models::TemplateRequestResponseV3::new(
            id.clone(),
            id,
            true,
            vec![name.clone()],
            Vec::new(),
            vec![name],
        ))
    }

    /// Checks every refusal for a rebuild of `record` and resolves its base.
    async fn plan_template_rebuild(
        &self,
        reference: &str,
        record: &SnapshotRecord,
        build_args: &HashMap<String, String>,
        config: &AppConfig,
    ) -> Result<RebuildPlan, models::Error> {
        if !matches!(record.source, SnapshotSource::Template { .. }) {
            return Err(Self::error(
                409,
                format!("{reference} is a sandbox snapshot, not a template"),
            ));
        }
        if let Some(successor) = &record.superseded_by {
            return Err(Self::error(
                409,
                format!(
                    "template {reference} was superseded by build {successor}; rebuild that build instead"
                ),
            ));
        }
        if template_build_status(record) != TemplateBuildStatus::Ready || record.committed.is_none()
        {
            return Err(Self::error(
                409,
                format!("template {reference} has no completed build to rebuild"),
            ));
        }
        let alias = record.alias.clone().ok_or_else(|| {
            Self::error(
                409,
                format!(
                    "template {reference} has no name, and only a named template can be rebuilt"
                ),
            )
        })?;
        // A build that lost its name without being marked superseded (an
        // interrupted swap) is not the template any more.
        let owner = self
            .snapshot_manager
            .resolve_committed_alias(alias.as_ref())
            .await
            .map_err(|err| Self::snapshot_manager_error(&err))?;
        if owner.as_ref() != Some(&record.id) {
            return Err(Self::error(
                409,
                format!("template '{alias}' now names another build; rebuild '{alias}' instead"),
            ));
        }

        let source = record
            .committed
            .as_ref()
            .and_then(|committed| committed.build_source.clone())
            .ok_or_else(|| {
                Self::error(
                    409,
                    format!(
                        "template '{alias}' was built before build sources were recorded and cannot be rebuilt automatically"
                    ),
                )
            })?;
        if let TemplateBuildSource::Dockerfile {
            dockerfile_digest, ..
        } = &source
        {
            return Err(Self::error(
                409,
                dockerfile_refusal(&alias, dockerfile_digest.as_deref()),
            ));
        }
        let recipe = source.recipe().cloned().ok_or_else(|| {
            Self::error(
                409,
                format!(
                    "template '{alias}' was built before its build steps were recorded and cannot be rebuilt automatically"
                ),
            )
        })?;
        check_build_args(
            &alias,
            recipe.build_args.as_deref().unwrap_or_default(),
            build_args,
        )?;

        let base = match source {
            TemplateBuildSource::Image {
                image_ref,
                image_digest,
                ..
            } => RebuildBase::Image {
                image_ref,
                image_digest,
            },
            TemplateBuildSource::Template { template_id, .. } => {
                RebuildBase::Template(self.current_base(&template_id, config).await?)
            }
            TemplateBuildSource::Dockerfile { .. } => {
                unreachable!("Dockerfile sources are refused above")
            }
        };

        Ok(RebuildPlan {
            alias,
            base,
            recipe,
            build_args: build_args.clone(),
            resources: record.resources,
        })
    }

    /// The newest build of a base template: the recorded build, or the build
    /// that superseded it, followed to its head. A base still on an older
    /// kernel is refused, because a build on top of it keeps that kernel.
    async fn current_base(
        &self,
        base_id: &SnapshotId,
        config: &AppConfig,
    ) -> Result<Arc<RunnableSnapshot>, models::Error> {
        let mut id = base_id.clone();
        for _ in 0..MAX_SUPERSESSION_HOPS {
            let record = self
                .snapshot_manager
                .get(id.to_string())
                .await
                .map_err(|err| Self::snapshot_manager_error(&err))?
                .ok_or_else(|| {
                    Self::error(
                        409,
                        format!("base template {base_id} no longer exists; rebuild the template it was built on instead"),
                    )
                })?;
            match record.superseded_by {
                Some(next) => id = next,
                None => {
                    let base = self
                        .snapshot_manager
                        .load_runnable(id.to_string())
                        .await
                        .map_err(|err| Self::snapshot_manager_error(&err))?
                        .ok_or_else(|| {
                            Self::error(409, format!("base template {id} has no completed build"))
                        })?;
                    if kernel_is_default(config, &base.committed().runtime_versions) == Some(false)
                    {
                        return Err(Self::error(
                            409,
                            format!(
                                "base template {id} was built under an older guest kernel; rebuild it first so this rebuild runs on the current kernel"
                            ),
                        ));
                    }
                    return Ok(base);
                }
            }
        }
        Err(Self::error(
            500,
            format!("base template {base_id} has too many superseded builds"),
        ))
    }

    /// Builds and publishes the replacement. It stays unnamed: the name moves
    /// only in `commit_rebuild`.
    async fn build_replacement(
        &self,
        plan: RebuildPlan,
        new_id: &SnapshotId,
        logger: crate::template::logs::BuildLogger,
    ) -> Result<(), TemplateBuildErrorReason> {
        let RebuildPlan {
            base,
            recipe,
            build_args,
            resources,
            ..
        } = plan;
        let spec = TemplateBuildSpec::new()
            .with_logger(logger)
            .resources(resources.cpu_count, resources.memory_mib);
        match base {
            RebuildBase::Image {
                image_ref,
                image_digest,
            } => {
                // Pin the recorded digest, so the rebuild does not drift to a
                // newer image pushed under the same tag.
                let requested = match image_digest {
                    Some(digest) => {
                        image_ref_with_digest(&image_ref, &digest).map_err(|error| {
                            TemplateBuildErrorReason::new(format!(
                                "recorded base image reference is invalid: {error:#}"
                            ))
                        })?
                    }
                    None => image_ref,
                };
                let resolved = resolve_template_rootfs_image(self, Some(requested.as_str()), None)
                    .await
                    .map_err(|error| TemplateBuildErrorReason::new(error.message))?;
                // Keep the resolved image's cache-owned commits alive until
                // the build publishes or fails.
                let _hold = self
                    .hold_build_image_commits(&new_id.to_string(), &resolved.overlaybd_config_path)
                    .await
                    .map_err(|error| TemplateBuildErrorReason::new(error.message))?;
                let mut image_configs = ImageConfigs::new();
                if let Some(config) = &resolved.raw_config {
                    image_configs.add(None::<String>, "/", config.clone());
                }
                let spec = spec
                    .with_resolved_overlaybd_image(resolved.overlaybd_config_path, image_configs)
                    .with_base_context(resolved.base_context.into())
                    .with_recorded_recipe(&recipe, &build_args)
                    .map_err(|error| TemplateBuildErrorReason::new(error.to_string()))?
                    .with_build_source(TemplateBuildSource::Image {
                        image_ref: resolved.image_ref,
                        image_digest: resolved.image_digest,
                        recipe: None,
                    });
                self.template_builder
                    .build_and_publish_with_id(self.snapshot_manager.as_ref(), new_id.clone(), spec)
                    .await
                    .map(|_| ())
                    .map_err(|error| handle_v2_pipeline_error(new_id, None, &error))
            }
            RebuildBase::Template(base) => {
                let spec = spec
                    .with_recorded_recipe(&recipe, &build_args)
                    .map_err(|error| TemplateBuildErrorReason::new(error.to_string()))?
                    .with_build_source(TemplateBuildSource::Template {
                        template_id: base.record().id.clone(),
                        recipe: None,
                    });
                self.template_builder
                    .build_from_snapshot_and_publish(
                        self.snapshot_manager.as_ref(),
                        spec,
                        new_id.clone(),
                        &base,
                    )
                    .await
                    .map(|_| ())
                    .map_err(|error| handle_v2_pipeline_error(new_id, None, &error))
            }
        }
    }
}

/// Moves the template name onto a finished replacement. When the build failed,
/// the name stays on the build it replaces.
async fn commit_rebuild(
    manager: &SnapshotManager,
    built: Result<(), TemplateBuildErrorReason>,
    old: &SnapshotId,
    new: &SnapshotId,
    alias: &SnapshotAlias,
) -> Result<(), TemplateBuildErrorReason> {
    built?;
    manager
        .replace_template_alias(alias, old, new)
        .await
        .map_err(|error| {
            TemplateBuildErrorReason::new(format!(
                "template '{alias}' did not move to the rebuilt build: {error}"
            ))
        })
}

/// Checks the build arguments a rebuild supplies against the names its recipe
/// uses: every name must be supplied, and no other name may be.
fn check_build_args(
    alias: &SnapshotAlias,
    used: &[String],
    supplied: &HashMap<String, String>,
) -> Result<(), models::Error> {
    let missing: Vec<&str> = used
        .iter()
        .map(String::as_str)
        .filter(|name| !supplied.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        return Err(models::Error::new(
            409,
            format!(
                "rebuilding template '{alias}' needs build arguments {}; pass each as NAME=VALUE",
                missing.join(", ")
            ),
        ));
    }
    let mut unused: Vec<&str> = supplied
        .keys()
        .map(String::as_str)
        .filter(|name| !used.iter().any(|used| used.as_str() == *name))
        .collect();
    if !unused.is_empty() {
        unused.sort_unstable();
        return Err(models::Error::new(
            400,
            format!(
                "template '{alias}' does not use build arguments {}",
                unused.join(", ")
            ),
        ));
    }
    Ok(())
}

fn dockerfile_refusal(alias: &SnapshotAlias, dockerfile_digest: Option<&str>) -> String {
    let dockerfile = dockerfile_digest
        .map(|digest| format!(" (Dockerfile {digest})"))
        .unwrap_or_default();
    format!(
        "template '{alias}' was built from a Dockerfile{dockerfile}; its build context exists only on the machine that ran `aenv build`, so the server cannot replay it. Rebuild it with `aenv build`"
    )
}

#[cfg(test)]
mod tests {
    use super::super::image_build::tests::test_api;
    use super::*;
    use crate::snapshot::mock::write_mock_built_artifacts;
    use crate::snapshot::{RecordedBuildStep, RecordedBuildStepKind, SnapshotPublishMetadata};
    use crate::volume::VolumeLimits;

    /// A recipe that runs one command after `ARG TOKEN` and `ARG REGION`.
    fn recipe_with_args(names: &[&str]) -> TemplateBuildRecipe {
        let mut steps: Vec<RecordedBuildStep> = names
            .iter()
            .map(|name| RecordedBuildStep {
                step: RecordedBuildStepKind::Arg {
                    name: name.to_string(),
                },
                source_step: None,
            })
            .collect();
        steps.push(RecordedBuildStep {
            step: RecordedBuildStepKind::Run {
                cmd: "make".to_string(),
            },
            source_step: None,
        });
        TemplateBuildRecipe {
            steps,
            build_args: (!names.is_empty())
                .then(|| names.iter().map(|name| name.to_string()).collect()),
            ..TemplateBuildRecipe::default()
        }
    }

    fn image_source(recipe: Option<TemplateBuildRecipe>) -> TemplateBuildSource {
        TemplateBuildSource::Image {
            image_ref: "registry.example/base:v1".to_string(),
            image_digest: None,
            recipe,
        }
    }

    /// Publishes a committed template, named when `alias` is given.
    async fn publish_template(
        api: &ApiImpl,
        alias: Option<&str>,
        build_source: Option<TemplateBuildSource>,
    ) -> SnapshotRecord {
        let workspace = tempfile::TempDir::new().unwrap();
        let (_, _, manifest) = write_mock_built_artifacts(workspace.path()).unwrap();
        let metadata = SnapshotPublishMetadata {
            alias: alias.map(|alias| SnapshotAlias::parse(alias).unwrap()),
            build_source,
            ..SnapshotPublishMetadata::mock()
        };
        api.snapshot_manager
            .publish(metadata, manifest, None)
            .await
            .unwrap()
    }

    async fn plan(
        api: &ApiImpl,
        record: &SnapshotRecord,
        build_args: &HashMap<String, String>,
    ) -> Result<RebuildPlan, models::Error> {
        api.plan_template_rebuild(
            &record.id.to_string(),
            record,
            build_args,
            &AppConfig::default(),
        )
        .await
    }

    #[tokio::test]
    async fn a_template_without_a_recipe_is_refused() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let legacy = publish_template(&api, Some("legacy"), Some(image_source(None))).await;

        let error = plan(&api, &legacy, &HashMap::new())
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 409);
        assert!(error
            .message
            .contains("before its build steps were recorded"));
    }

    #[tokio::test]
    async fn a_template_without_a_build_source_is_refused() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let legacy = publish_template(&api, Some("oldest"), None).await;

        let error = plan(&api, &legacy, &HashMap::new())
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 409);
        assert!(error.message.contains("before build sources were recorded"));
    }

    #[tokio::test]
    async fn a_dockerfile_template_is_refused_because_its_context_is_client_side() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let dockerfile = publish_template(
            &api,
            Some("from-dockerfile"),
            Some(TemplateBuildSource::Dockerfile {
                image_digest: None,
                dockerfile_digest: Some(format!("sha256:{}", "c".repeat(64))),
            }),
        )
        .await;

        let error = plan(&api, &dockerfile, &HashMap::new())
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 409);
        assert!(error.message.contains("built from a Dockerfile"));
        assert!(error.message.contains("aenv build"));
    }

    #[tokio::test]
    async fn a_rebuild_names_the_build_arguments_it_is_missing() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let record = publish_template(
            &api,
            Some("with-args"),
            Some(image_source(Some(recipe_with_args(&["TOKEN", "REGION"])))),
        )
        .await;
        let supplied = HashMap::from([("REGION".to_string(), "eu".to_string())]);

        let error = plan(&api, &record, &supplied)
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 409);
        assert!(error.message.contains("TOKEN"), "{}", error.message);
        assert!(!error.message.contains("REGION"), "{}", error.message);
    }

    #[tokio::test]
    async fn a_rebuild_refuses_build_arguments_the_template_does_not_use() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let record = publish_template(
            &api,
            Some("no-args"),
            Some(image_source(Some(recipe_with_args(&[])))),
        )
        .await;
        let supplied = HashMap::from([("STRAY".to_string(), "x".to_string())]);

        let error = plan(&api, &record, &supplied)
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 400);
        assert!(error.message.contains("STRAY"), "{}", error.message);
    }

    #[tokio::test]
    async fn supplied_build_arguments_proceed_and_are_never_stored() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let record = publish_template(
            &api,
            Some("secret-args"),
            Some(image_source(Some(recipe_with_args(&["TOKEN"])))),
        )
        .await;
        let supplied = HashMap::from([("TOKEN".to_string(), "hunter2".to_string())]);

        let planned = plan(&api, &record, &supplied)
            .await
            .expect("rebuild proceeds");

        assert_eq!(
            planned.build_args.get("TOKEN").map(String::as_str),
            Some("hunter2")
        );
        let stored = api
            .snapshot_manager
            .get(record.id.to_string())
            .await
            .unwrap()
            .unwrap();
        let json = serde_json::to_string(&stored).unwrap();
        assert!(!json.contains("hunter2"), "build argument value stored");
        let names = stored
            .committed
            .as_ref()
            .and_then(|committed| committed.build_source.as_ref())
            .and_then(|source| source.recipe())
            .and_then(|recipe| recipe.build_args.clone());
        assert_eq!(names, Some(vec!["TOKEN".to_string()]));
    }

    #[tokio::test]
    async fn a_superseded_build_is_refused_with_a_pointer_to_its_successor() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let old = publish_template(
            &api,
            Some("app"),
            Some(image_source(Some(recipe_with_args(&[])))),
        )
        .await;
        let new =
            publish_template(&api, None, Some(image_source(Some(recipe_with_args(&[]))))).await;
        api.snapshot_manager
            .replace_template_alias(&SnapshotAlias::parse("app").unwrap(), &old.id, &new.id)
            .await
            .unwrap();
        let superseded = api
            .snapshot_manager
            .get(old.id.to_string())
            .await
            .unwrap()
            .unwrap();

        let error = plan(&api, &superseded, &HashMap::new())
            .await
            .err()
            .expect("rebuild should be refused");

        assert_eq!(error.code, 409);
        assert!(
            error.message.contains(&new.id.to_string()),
            "{}",
            error.message
        );
    }

    #[tokio::test]
    async fn a_base_template_resolves_to_the_build_that_superseded_it() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let base = publish_template(&api, Some("base"), None).await;
        let replacement = publish_template(&api, None, None).await;
        api.snapshot_manager
            .replace_template_alias(
                &SnapshotAlias::parse("base").unwrap(),
                &base.id,
                &replacement.id,
            )
            .await
            .unwrap();

        let current = api
            .current_base(&base.id, &AppConfig::default())
            .await
            .expect("base resolves");

        assert_eq!(current.record().id, replacement.id);
    }

    #[tokio::test]
    async fn a_failed_rebuild_leaves_the_name_on_the_previous_build() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let old = publish_template(&api, Some("app"), None).await;
        let replacement = publish_template(&api, None, None).await;
        let alias = SnapshotAlias::parse("app").unwrap();

        let outcome = commit_rebuild(
            &api.snapshot_manager,
            Err(TemplateBuildErrorReason::new(
                "build step failed: RUN false",
            )),
            &old.id,
            &replacement.id,
            &alias,
        )
        .await;

        assert_eq!(outcome.unwrap_err().message, "build step failed: RUN false");
        assert_eq!(
            api.snapshot_manager
                .resolve_committed_alias("app")
                .await
                .unwrap(),
            Some(old.id.clone())
        );
        let old_record = api
            .snapshot_manager
            .get(old.id.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old_record.superseded_by, None);
    }

    #[tokio::test]
    async fn a_finished_rebuild_moves_the_name_to_the_replacement() {
        let (_root, api, _) = test_api(VolumeLimits::default()).await.unwrap();
        let old = publish_template(&api, Some("app"), None).await;
        let replacement = publish_template(&api, None, None).await;
        let alias = SnapshotAlias::parse("app").unwrap();

        commit_rebuild(
            &api.snapshot_manager,
            Ok(()),
            &old.id,
            &replacement.id,
            &alias,
        )
        .await
        .expect("rebuild commits");

        assert_eq!(
            api.snapshot_manager
                .resolve_committed_alias("app")
                .await
                .unwrap(),
            Some(replacement.id.clone())
        );
    }
}
