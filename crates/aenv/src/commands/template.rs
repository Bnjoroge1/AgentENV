use crate::client::{
    templates::{build_status, RebuildRefused, Template},
    Client,
};
use crate::output::{self, Format};
use crate::progress::{format_elapsed, BuildProgress};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use clap::{Args as ClapArgs, Subcommand};
use std::{
    collections::BTreeMap,
    thread,
    time::{Duration, Instant},
};
use tabled::Tabled;

const BUILD_STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// List all templates
    #[command(visible_alias = "ls")]
    List {
        #[arg(long, value_enum)]
        output: Option<Format>,
    },
    /// Delete a template by ID or name
    #[command(visible_alias = "rm")]
    Delete {
        #[arg(add = crate::commands::completion::add_any_template_candidates())]
        template: String,
    },
    /// Watch a template build until it succeeds or fails
    Watch {
        #[arg(add = crate::commands::completion::add_pending_template_candidates())]
        template: String,
    },
    /// Rebuild a template under the node's current guest kernel. Its name moves
    /// to the new build once that build is ready.
    Rebuild {
        /// Template name or ID; leave it out with --all
        #[arg(add = crate::commands::completion::add_any_template_candidates())]
        template: Option<String>,
        /// Value for a build argument the template uses, as NAME=VALUE; repeatable
        #[arg(long = "build-arg", value_name = "NAME=VALUE", conflicts_with = "all")]
        build_args: Vec<String>,
        /// Rebuild every template, oldest first
        #[arg(long, conflicts_with = "template")]
        all: bool,
        /// With --all, rebuild only templates built under a kernel other than the node's default
        #[arg(long = "stale-kernel", requires = "all")]
        stale_kernel: bool,
    },
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    match args.cmd {
        Sub::List { output } => list(&client, output::resolve(output)),
        Sub::Delete { template } => delete(&client, &template),
        Sub::Watch { template } => watch(&client, &template),
        Sub::Rebuild {
            template,
            build_args,
            all,
            stale_kernel,
        } => rebuild(&client, template, &build_args, all, stale_kernel),
    }
}

#[derive(Tabled)]
struct Row {
    name: String,
    #[tabled(rename = "TEMPLATE ID")]
    template_id: String,
    #[tabled(rename = "STATUS")]
    status: String,
    #[tabled(rename = "CPU")]
    cpu: String,
    #[tabled(rename = "MEM (MiB)")]
    mem: String,
    #[tabled(rename = "DISK (MiB)")]
    disk: String,
    #[tabled(rename = "KERNEL")]
    kernel: String,
    #[tabled(rename = "UPDATED")]
    updated: String,
}

fn list(client: &Client, format: Format) -> Result<()> {
    let templates = client.list_templates()?;
    output::render(format, &templates, |t: &Template| Row {
        name: output::dash(
            t.names
                .first()
                .cloned()
                .or_else(|| t.aliases.first().cloned()),
        ),
        template_id: t.template_id.clone(),
        status: output::dash(t.build_status.clone()),
        cpu: output::dash(t.cpu_count),
        mem: output::dash(t.memory_mib),
        disk: output::dash(t.disk_size_mib),
        kernel: kernel_label(t),
        updated: output::dash(t.updated_at.clone()),
    })
}

/// The guest kernel a template was built under: its recorded release, marked
/// `(stale)` when it is not the node's default kernel.
fn kernel_label(template: &Template) -> String {
    let release = template.kernel_version.as_deref().unwrap_or("unknown");
    match template.kernel_is_default {
        Some(false) => format!("{release} (stale)"),
        _ => release.to_string(),
    }
}

fn delete(client: &Client, arg: &str) -> Result<()> {
    let id = crate::commands::resolve_template(client, arg)?;
    client.delete_template(&id)?;
    println!("Deleted template {}", id);
    Ok(())
}

fn watch(client: &Client, arg: &str) -> Result<()> {
    let id = crate::commands::resolve_template(client, arg)?;
    let progress = BuildProgress::with_steps(true, 6)?;
    progress.stage(1, "Resolving base image");
    wait_for_build(client, &id, &id, arg, None, &progress, None)
}

pub(crate) fn wait_for_build(
    client: &Client,
    template_id: &str,
    build_id: &str,
    name: &str,
    deadline: Option<Instant>,
    progress: &BuildProgress,
    overall_started: Option<Instant>,
) -> Result<()> {
    let mut logs_offset = 0usize;
    let mut phase = Some(BuildPhase::new(1, "Resolving base image", None));
    let mut build_started = None;
    let mut build_finished = None;

    loop {
        let info = client.template_build_status(template_id, build_id, logs_offset)?;
        if info.template_id != template_id || info.build_id != build_id {
            bail!(
                "Build status response mismatch: expected template {template_id} build {build_id}, got template {} build {}",
                info.template_id,
                info.build_id
            );
        }
        logs_offset += info.log_entries.len();
        for entry in &info.log_entries {
            if entry.message.starts_with("template build started") {
                build_started.get_or_insert(entry.timestamp);
            }
            if let Some((stage, message)) = build_phase(&entry.message) {
                advance_build_phase(progress, &mut phase, stage, message, entry.timestamp);
                continue;
            }
            if entry.message.starts_with("template build completed") {
                build_finished = Some(entry.timestamp);
                finish_build_phase(progress, &mut phase, Some(entry.timestamp));
                continue;
            }
            if is_build_lifecycle_log(&entry.message) {
                continue;
            }
            print_build_log(entry, progress);
        }

        // The status endpoint returns at most 100 entries. Drain an existing
        // backlog before sleeping or handling a terminal status.
        if info.log_entries.len() == 100 {
            continue;
        }

        match info.status.as_str() {
            build_status::READY => {
                finish_build_phase(progress, &mut phase, build_finished);
                progress.finish();
                let elapsed = overall_started
                    .map(|started| started.elapsed())
                    .or_else(|| {
                        timestamp_elapsed(build_started, build_finished.unwrap_or_else(Utc::now))
                    });
                if let Some(elapsed) = elapsed {
                    println!(
                        "Template {template_id} is ready in {}.",
                        format_elapsed(elapsed)
                    );
                } else {
                    println!("Template {template_id} is ready.");
                }
                return Ok(());
            }
            build_status::ERROR => {
                progress.finish();
                let reason = info
                    .reason
                    .map(format_build_failure_reason)
                    .unwrap_or_else(|| "unknown error".to_string());
                bail!("Build failed: {reason}");
            }
            build_status::WAITING | build_status::BUILDING => {}
            other => progress.println(&format!("Build returned unknown status: {other}")),
        }

        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            progress.finish();
            bail!(
                "Timed out waiting for build. Resume with: aenv template watch {}",
                name
            );
        }
        thread::sleep(BUILD_STATUS_POLL_INTERVAL);
    }
}

struct BuildPhase {
    stage: u64,
    message: &'static str,
    timestamp: Option<DateTime<Utc>>,
    observed_at: Instant,
}

impl BuildPhase {
    fn new(stage: u64, message: &'static str, timestamp: Option<DateTime<Utc>>) -> Self {
        Self {
            stage,
            message,
            timestamp,
            observed_at: Instant::now(),
        }
    }
}

fn build_phase(message: &str) -> Option<(u64, &'static str)> {
    if message.starts_with("template build started") {
        Some((1, "Resolving base image"))
    } else if message.starts_with("template build base image resolved")
        || message.starts_with("template build base template resolved")
        || message.starts_with("executing template build")
    {
        Some((2, "Starting template build sandbox"))
    } else if message.starts_with("template build sandbox started") {
        Some((3, "Running build and startup checks"))
    } else if message.starts_with("capturing template snapshot") {
        Some((4, "Capturing template snapshot"))
    } else if message.starts_with("publishing template snapshot") {
        Some((5, "Publishing template snapshot"))
    } else {
        None
    }
}

fn is_build_lifecycle_log(message: &str) -> bool {
    message.starts_with("template snapshot published")
}

fn advance_build_phase(
    progress: &BuildProgress,
    phase: &mut Option<BuildPhase>,
    stage: u64,
    message: &'static str,
    timestamp: DateTime<Utc>,
) {
    if let Some(current) = phase.as_mut() {
        if current.stage == stage {
            current.timestamp.get_or_insert(timestamp);
            return;
        }
        if current.stage > stage {
            return;
        }
    }
    finish_build_phase(progress, phase, Some(timestamp));
    progress.stage(stage, message);
    *phase = Some(BuildPhase::new(stage, message, Some(timestamp)));
}

fn finish_build_phase(
    progress: &BuildProgress,
    phase: &mut Option<BuildPhase>,
    finished_at: Option<DateTime<Utc>>,
) {
    if let Some(phase) = phase.take() {
        let elapsed = finished_at
            .and_then(|finished| timestamp_elapsed(phase.timestamp, finished))
            .unwrap_or_else(|| phase.observed_at.elapsed());
        progress.println(&format!(
            "✓ {} [{}]",
            phase.message,
            format_elapsed(elapsed)
        ));
    }
}

fn timestamp_elapsed(started: Option<DateTime<Utc>>, finished: DateTime<Utc>) -> Option<Duration> {
    (finished - started?).to_std().ok()
}

fn print_build_log(entry: &crate::client::templates::BuildLogEntry, progress: &BuildProgress) {
    let line = match entry.level.as_str() {
        "debug" => return,
        "info" => entry.message.clone(),
        level => format!("[{level}] {}", entry.message),
    };
    progress.println(&line);
}

fn format_build_failure_reason(reason: crate::client::templates::BuildStatusReason) -> String {
    let message = if reason.message.trim().is_empty() {
        "unknown error".to_string()
    } else {
        reason.message
    };

    match reason.step.filter(|step| !step.trim().is_empty()) {
        Some(step) => format!("{message} (step: {step})"),
        None => message,
    }
}

/// Parses repeated `NAME=VALUE` build arguments. The values go to the server
/// with the rebuild request and are not stored there.
fn parse_build_args(args: &[String]) -> Result<BTreeMap<String, String>> {
    let mut parsed = BTreeMap::new();
    for arg in args {
        let (name, value) = arg
            .split_once('=')
            .with_context(|| format!("build argument '{arg}' must be NAME=VALUE"))?;
        ensure!(!name.is_empty(), "build argument '{arg}' has no name");
        parsed.insert(name.to_string(), value.to_string());
    }
    Ok(parsed)
}

fn rebuild(
    client: &Client,
    template: Option<String>,
    build_args: &[String],
    all: bool,
    stale_kernel: bool,
) -> Result<()> {
    if all {
        return rebuild_all(client, stale_kernel);
    }
    let Some(template) = template else {
        bail!("name or ID of a template is required, or pass --all");
    };
    let build_args = parse_build_args(build_args)?;
    rebuild_one(client, &template, &build_args, &template)
}

/// Rebuilds every template, or with `stale_only` only those built under another
/// kernel than the node's default. Each rebuild finishes before the next one
/// starts. Templates the server refuses are skipped; the run fails if any
/// rebuild fails.
fn rebuild_all(client: &Client, stale_only: bool) -> Result<()> {
    let queue = rebuild_queue(client.list_templates()?, stale_only);
    if queue.is_empty() {
        println!("No templates to rebuild.");
        return Ok(());
    }
    let (mut rebuilt, mut skipped, mut failed) = (0usize, 0usize, 0usize);
    for (index, template) in queue.iter().enumerate() {
        let name = display_name(template);
        println!(
            "[{}/{}] {name} ({})",
            index + 1,
            queue.len(),
            template.template_id
        );
        match rebuild_one(client, &template.template_id, &BTreeMap::new(), &name) {
            Ok(()) => rebuilt += 1,
            Err(error) if error.downcast_ref::<RebuildRefused>().is_some() => {
                skipped += 1;
                println!("  skipped: {error}");
            }
            Err(error) => {
                failed += 1;
                println!("  failed: {error:#}");
            }
        }
    }
    println!("{rebuilt} rebuilt, {skipped} skipped, {failed} failed.");
    if failed > 0 {
        bail!("{failed} template(s) failed to rebuild");
    }
    Ok(())
}

/// Starts one rebuild and waits for its build to finish.
fn rebuild_one(
    client: &Client,
    template: &str,
    build_args: &BTreeMap<String, String>,
    name: &str,
) -> Result<()> {
    let started = client.rebuild_template(template, build_args)?;
    let progress = BuildProgress::with_steps(true, 6)?;
    wait_for_build(
        client,
        &started.template_id,
        &started.build_id,
        name,
        None,
        &progress,
        None,
    )
}

/// The templates `--all` rebuilds, oldest first. A base template is always
/// created before the templates built on it, so each base is rebuilt before the
/// templates that depend on it.
fn rebuild_queue(templates: Vec<Template>, stale_only: bool) -> Vec<Template> {
    let mut queue: Vec<Template> = templates
        .into_iter()
        .filter(|template| !stale_only || template.kernel_is_default == Some(false))
        .collect();
    queue.sort_by_key(|template| {
        template
            .created_at
            .as_deref()
            .and_then(|created| DateTime::parse_from_rfc3339(created).ok())
    });
    queue
}

fn display_name(template: &Template) -> String {
    template
        .names
        .first()
        .or(template.aliases.first())
        .cloned()
        .unwrap_or_else(|| template.template_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(json: serde_json::Value) -> Template {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn kernel_label_marks_stale_and_unknown_kernels() {
        let current = template(serde_json::json!({
            "templateID": "t", "buildID": "b",
            "kernelVersion": "6.18.0-preloop3", "kernelIsDefault": true,
        }));
        let stale = template(serde_json::json!({
            "templateID": "t", "buildID": "b",
            "kernelVersion": "6.1.175", "kernelIsDefault": false,
        }));
        let unknown = template(serde_json::json!({"templateID": "t", "buildID": "b"}));

        assert_eq!(kernel_label(&current), "6.18.0-preloop3");
        assert_eq!(kernel_label(&stale), "6.1.175 (stale)");
        assert_eq!(kernel_label(&unknown), "unknown");
    }

    fn template_ids(templates: &[Template]) -> Vec<&str> {
        templates.iter().map(|t| t.template_id.as_str()).collect()
    }

    #[test]
    fn stale_filter_keeps_only_templates_built_under_another_kernel() {
        let stale = template(serde_json::json!({
            "templateID": "stale", "buildID": "stale", "kernelIsDefault": false,
        }));
        let current = template(serde_json::json!({
            "templateID": "current", "buildID": "current", "kernelIsDefault": true,
        }));
        let unknown = template(serde_json::json!({"templateID": "unknown", "buildID": "unknown"}));

        let queue = rebuild_queue(vec![current, unknown, stale], true);

        assert_eq!(template_ids(&queue), ["stale"]);
    }

    #[test]
    fn rebuild_queue_orders_by_instant_not_by_text() {
        // As text, "...01.500Z" sorts before "...01Z", but it is the later instant.
        let base = template(serde_json::json!({
            "templateID": "base", "buildID": "base", "createdAt": "2026-11-01T00:00:01Z",
        }));
        let child = template(serde_json::json!({
            "templateID": "child", "buildID": "child", "createdAt": "2026-11-01T00:00:01.500Z",
        }));

        let queue = rebuild_queue(vec![child, base], false);

        assert_eq!(template_ids(&queue), ["base", "child"]);
    }

    #[test]
    fn build_args_split_on_the_first_equals_sign() {
        let parsed = parse_build_args(&["TOKEN=a=b".to_string(), "EMPTY=".to_string()]).unwrap();

        assert_eq!(parsed.get("TOKEN").map(String::as_str), Some("a=b"));
        assert_eq!(parsed.get("EMPTY").map(String::as_str), Some(""));
        assert!(parse_build_args(&["NOVALUE".to_string()]).is_err());
        assert!(parse_build_args(&["=value".to_string()]).is_err());
    }
}
