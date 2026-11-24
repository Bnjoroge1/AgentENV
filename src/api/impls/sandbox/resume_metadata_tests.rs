//! Resume-time attribution labels through the control-plane API.
//!
//! A resume replaces the reserved `preloop.attr.*` keys of a paused member
//! wholesale, the response and later reads report the stored metadata, and a
//! request that carries keys outside the namespace is rejected. Runs against
//! the mock sandbox backend, so no KVM or root is needed.

use std::sync::Arc;

use axum::body::Body;
use axum::Router;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::api::impls::image_build::tests::test_api_with_factory;
use crate::sandbox::mock::{MockBackendFactory, MockBehavior};
use crate::volume::VolumeLimits;

const API_KEY: &str = "build-cleanup-test-api-key-0123456789";

async fn app() -> (tempfile::TempDir, Router) {
    let factory = Arc::new(MockBackendFactory::with_behavior(Arc::new(
        MockBehavior::new(),
    ))) as Arc<dyn crate::sandbox::SandboxBackendFactory>;
    let (root, api, _) = test_api_with_factory(VolumeLimits::default(), factory)
        .await
        .expect("test api");
    (root, crate::api::server::new(Arc::new(api)))
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost")
        .header("x-api-key", API_KEY)
        .header("content-type", "application/json");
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

/// Creates a sandbox with `metadata` and pauses it, so the resume has a paused
/// record whose labels it can replace.
async fn paused_sandbox(app: &Router, metadata: &str) -> String {
    let (status, created) = send(
        app,
        "POST",
        "/sandboxes",
        &format!(r#"{{"templateID": "test-template", "metadata": {metadata}}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {created}");
    let sandbox_id = created["sandboxID"]
        .as_str()
        .expect("created sandbox id")
        .to_owned();
    let (status, answer) = send(app, "POST", &format!("/sandboxes/{sandbox_id}/pause"), "").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "pause failed: {answer}");
    sandbox_id
}

/// A resume that carries labels replaces the reserved keys wholesale, keeps
/// foreign keys, reports the stored metadata in its response, and the labels
/// are visible to a later GET and to the metadata-filtered list.
#[tokio::test]
async fn resume_metadata_replaces_reserved_labels_and_get_and_list_report_them() {
    let (_root, app) = app().await;
    let sandbox_id = paused_sandbox(
        &app,
        r#"{"team": "infra", "preloop.attr.run": "run-1", "preloop.attr.job": "job-1"}"#,
    )
    .await;

    let (status, resumed) = send(
        &app,
        "POST",
        &format!("/sandboxes/{sandbox_id}/resume"),
        r#"{"timeout": 60, "metadata": {"preloop.attr.run": "run-2"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resume failed: {resumed}");
    assert_eq!(
        resumed["metadata"],
        serde_json::json!({"team": "infra", "preloop.attr.run": "run-2"}),
        "the response carries the stored metadata"
    );

    let (status, detail) = send(&app, "GET", &format!("/sandboxes/{sandbox_id}"), "").await;
    assert_eq!(status, StatusCode::OK, "get failed: {detail}");
    assert_eq!(
        detail["metadata"],
        serde_json::json!({"team": "infra", "preloop.attr.run": "run-2"}),
        "the stored labels are what a later GET reports"
    );

    let (status, list) = send(
        &app,
        "GET",
        "/sandboxes?metadata=preloop.attr.run%3Drun-2",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list failed: {list}");
    let ids: Vec<&str> = list
        .as_array()
        .expect("listing is an array")
        .iter()
        .filter_map(|entry| entry["sandboxID"].as_str())
        .collect();
    assert!(
        ids.contains(&sandbox_id.as_str()),
        "the metadata-filtered list misses the resumed sandbox: {list}"
    );
}

/// Resume metadata is attribution-only: keys outside the reserved namespace
/// are rejected with 400, a resume without metadata keeps the stored labels,
/// and a second resume on the running sandbox replaces them again.
#[tokio::test]
async fn resume_metadata_rejects_foreign_keys_and_keeps_labels_when_omitted() {
    let (_root, app) = app().await;
    let sandbox_id =
        paused_sandbox(&app, r#"{"team": "infra", "preloop.attr.run": "run-1"}"#).await;

    let (status, error) = send(
        &app,
        "POST",
        &format!("/sandboxes/{sandbox_id}/resume"),
        r#"{"metadata": {"owner": "preloop"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer: {error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("preloop.attr.")),
        "the rejection names the reserved namespace: {error}"
    );

    // Without metadata the paused record's labels stay.
    let (status, resumed) = send(
        &app,
        "POST",
        &format!("/sandboxes/{sandbox_id}/resume"),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resume failed: {resumed}");
    assert_eq!(
        resumed["metadata"],
        serde_json::json!({"team": "infra", "preloop.attr.run": "run-1"})
    );

    // A resume of the running sandbox replaces the reserved keys in memory.
    let (status, replaced) = send(
        &app,
        "POST",
        &format!("/sandboxes/{sandbox_id}/resume"),
        r#"{"metadata": {"preloop.attr.run": "run-2", "preloop.attr.job": "job-2"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resume failed: {replaced}");
    assert_eq!(
        replaced["metadata"],
        serde_json::json!({
            "team": "infra",
            "preloop.attr.run": "run-2",
            "preloop.attr.job": "job-2",
        })
    );
}

/// The async path applies the same namespace rule up front: a foreign key
/// answers 400 rather than a 202 whose operation only fails once it runs, and
/// the escaped rejection text cannot smuggle log lines through the error.
#[tokio::test]
async fn async_resume_metadata_rejects_foreign_keys_with_400() {
    let (_root, app) = app().await;
    let sandbox_id =
        paused_sandbox(&app, r#"{"team": "infra", "preloop.attr.run": "run-1"}"#).await;

    let (status, error) = send(
        &app,
        "POST",
        &format!("/sandboxes/{sandbox_id}/resume?async=true"),
        r#"{"metadata": {"owner\nforged": "x"}}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an async resume with a foreign key must answer 400, not 202: {error}"
    );
    let message = error["message"].as_str().expect("error message");
    assert!(
        message.contains("preloop.attr."),
        "the rejection names the reserved namespace: {error}"
    );
    assert!(
        !message.contains('\n'),
        "caller control characters are escaped in the rejection: {error}"
    );
}
