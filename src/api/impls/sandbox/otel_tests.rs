//! Trace propagation through the control-plane API, against the mock sandbox
//! backend: a request's `traceparent` decides what is exported and under which
//! trace, and the lifecycle's stages nest beneath the request.

use std::sync::Arc;
use std::time::Duration;

use agentenv_observability::otel::testing::{ExportedSpan, InMemoryTracing};
use axum::body::Body;
use axum::Router;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;
use tracing_subscriber::layer::SubscriberExt;

use crate::api::impls::image_build::tests::test_api_with_factory;
use crate::sandbox::mock::{MockBackendFactory, MockBehavior};
use crate::volume::VolumeLimits;

const API_KEY: &str = "build-cleanup-test-api-key-0123456789";
const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

async fn app() -> (tempfile::TempDir, Router) {
    let factory = Arc::new(MockBackendFactory::with_behavior(Arc::new(
        MockBehavior::new(),
    ))) as Arc<dyn crate::sandbox::SandboxBackendFactory>;
    let (root, api, _) = test_api_with_factory(VolumeLimits::default(), factory)
        .await
        .expect("test api");
    (root, crate::api::server::new(Arc::new(api)))
}

fn traceparent(parent: &str, flags: &str) -> String {
    format!("00-{TRACE_ID}-{parent}-{flags}")
}

/// Sends one request; `traceparent` is the caller's trace context, if any.
async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: &str,
    traceparent: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost")
        .header("x-api-key", API_KEY)
        .header("content-type", "application/json");
    if let Some(traceparent) = traceparent {
        request = request.header("traceparent", traceparent);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

const CREATE_BODY: &str = r#"{
    "templateID": "test-template",
    "metadata": {"preloop.attr.run": "run-1", "team": "infra"}
}"#;

/// Drives create, pause, resume and snapshot, each under `traceparent`'s trace.
async fn lifecycle(app: &Router, traceparent: impl Fn(&str) -> Option<String>) -> String {
    let (status, sandbox) = send(
        app,
        "POST",
        "/sandboxes",
        CREATE_BODY,
        traceparent("00000000000000a1").as_deref(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sandbox}");
    let sandbox_id = sandbox["sandboxID"].as_str().unwrap().to_owned();
    for (suffix, parent, body) in [
        ("pause", "00000000000000a2", ""),
        ("resume", "00000000000000a3", "{}"),
        ("snapshots", "00000000000000a4", "{}"),
    ] {
        let (status, answer) = send(
            app,
            "POST",
            &format!("/sandboxes/{sandbox_id}/{suffix}"),
            body,
            traceparent(parent).as_deref(),
        )
        .await;
        assert!(status.is_success(), "{suffix}: {status} {answer}");
    }
    sandbox_id
}

fn named<'a>(spans: &'a [ExportedSpan], name: &str) -> Vec<&'a ExportedSpan> {
    spans.iter().filter(|span| span.name == name).collect()
}

fn child_of<'a>(
    spans: &'a [ExportedSpan],
    parent: &ExportedSpan,
    name: &str,
) -> Option<&'a ExportedSpan> {
    spans
        .iter()
        .find(|span| span.name == name && span.parent_span_id == parent.span_id)
}

/// Waits for the detached snapshot publication's stage to end.
async fn spans_after_publication(tracing: &InMemoryTracing) -> Vec<ExportedSpan> {
    for _ in 0..200 {
        let spans = tracing.spans();
        if !named(&spans, "publish").is_empty() {
            return spans;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the snapshot publication stage never ended");
}

#[tokio::test(flavor = "current_thread")]
async fn a_sampled_traceparent_exports_the_request_and_its_stages_under_the_callers_trace() {
    let (_root, app) = app().await;
    let tracing = InMemoryTracing::new(0.0);
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(tracing.layer()));

    let sandbox_id = lifecycle(&app, |parent| Some(traceparent(parent, "01"))).await;
    let spans = spans_after_publication(&tracing).await;

    for span in &spans {
        assert_eq!(span.trace_id.to_string(), TRACE_ID, "{}", span.name);
    }

    // Create: request span under the caller's span, the generated handler span
    // under it, then the stages, with the lifecycle span inside `create_sandbox`.
    let request = named(&spans, "POST /sandboxes")[0];
    assert_eq!(request.parent_span_id.to_string(), "00000000000000a1");
    assert_eq!(request.attributes["http.route"], "/sandboxes");
    assert_eq!(request.attributes["http.response.status_code"], "201");
    let handler = child_of(&spans, request, "sandboxes_post").expect("handler span");
    for stage in ["load_snapshot", "resolve_attached_drives", "create_sandbox"] {
        let stage_span = child_of(&spans, handler, stage).unwrap_or_else(|| panic!("{stage}"));
        assert_eq!(stage_span.attributes["operation"], "create_warm");
        assert_eq!(stage_span.attributes["stage"], stage);
    }
    let create_stage = child_of(&spans, handler, "create_sandbox").unwrap();
    let lifecycle_span = child_of(&spans, create_stage, "create_sandbox").expect("lifecycle span");
    assert_eq!(lifecycle_span.attributes["sandbox_id"], sandbox_id);
    assert_eq!(lifecycle_span.attributes["preloop.attr.run"], "run-1");
    assert!(
        !lifecycle_span.attributes.contains_key("team"),
        "only preloop.attr.* labels become attributes: {:?}",
        lifecycle_span.attributes
    );
    assert!(lifecycle_span.attributes.contains_key("template_id"));
    // The handler span carries the same identity for the API-level view.
    assert_eq!(handler.attributes["sandbox_id"], sandbox_id);
    assert_eq!(handler.attributes["preloop.attr.run"], "run-1");

    // Pause, resume and snapshot: each request span carries the sandbox id from
    // its path, and the stage and lifecycle spans nest beneath it.
    for (route, parent, handler_name, stage, lifecycle_name) in [
        (
            "pause",
            "00000000000000a2",
            "sandboxes_sandbox_id_pause_post",
            "pause",
            "pause_sandbox",
        ),
        (
            "resume",
            "00000000000000a3",
            "sandboxes_sandbox_id_resume_post",
            "resume",
            "resume_sandbox",
        ),
        (
            "snapshots",
            "00000000000000a4",
            "sandboxes_sandbox_id_snapshots_post",
            "capture",
            "capture_snapshot",
        ),
    ] {
        let request = spans
            .iter()
            .find(|span| span.parent_span_id.to_string() == parent)
            .unwrap_or_else(|| panic!("{route} request span"));
        assert_eq!(
            request.name,
            format!("POST /sandboxes/{{sandbox_id}}/{route}")
        );
        assert_eq!(request.attributes["sandbox_id"], sandbox_id);
        let handler = child_of(&spans, request, handler_name).expect(handler_name);
        let stage_span = child_of(&spans, handler, stage).unwrap_or_else(|| panic!("{stage}"));
        let lifecycle_span = child_of(&spans, stage_span, lifecycle_name).expect(lifecycle_name);
        assert_eq!(lifecycle_span.attributes["sandbox_id"], sandbox_id);
        assert_eq!(
            lifecycle_span.attributes["preloop.attr.run"], "run-1",
            "{lifecycle_name}"
        );
    }
    // The snapshot's publication runs detached from the request and still
    // nests in its trace.
    let snapshot_handler = named(&spans, "sandboxes_sandbox_id_snapshots_post")[0];
    assert!(child_of(&spans, snapshot_handler, "publish").is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unsampled_parent_exports_nothing_even_when_roots_are_sampled() {
    let (_root, app) = app().await;
    let tracing = InMemoryTracing::new(1.0);
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(tracing.layer()));

    let (status, body) = send(
        &app,
        "POST",
        "/sandboxes",
        CREATE_BODY,
        Some(&traceparent("00000000000000a1", "00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(tracing.spans().is_empty(), "{:?}", tracing.spans());
}

#[tokio::test(flavor = "current_thread")]
async fn no_parent_follows_the_root_ratio() {
    let (_root, app) = app().await;
    let off = InMemoryTracing::new(0.0);
    {
        let _guard =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(off.layer()));
        lifecycle(&app, |_| None).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(off.spans().is_empty(), "{:?}", off.spans());

    let on = InMemoryTracing::new(1.0);
    let spans = {
        let _guard =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(on.layer()));
        lifecycle(&app, |_| None).await;
        spans_after_publication(&on).await
    };
    let request = named(&spans, "POST /sandboxes")[0];
    assert_ne!(request.trace_id.to_string(), TRACE_ID);
    assert_eq!(request.parent_span_id.to_string(), "0000000000000000");
    assert!(child_of(&spans, request, "sandboxes_post").is_some());
}
