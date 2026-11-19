use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, LazyLock,
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use async_trait::async_trait;
use tokio::time::{sleep, Duration};
use tracing::{debug, trace};

use crate::logging::LogLevel;
use crate::sandbox::logs::{LogDecoder, LogPage, MAX_LOG_BYTES};
use crate::sandbox::{EnvdAccessToken, GuestMetric, SandboxLogEntry};
use envd::filesystem::{FileType, FilesystemClient, ListDirRequest, StatRequest};
use envd::http_client::apis::{
    configuration::{ApiKey, Configuration},
    default_api,
};
use envd::http_client::models::InitPostRequest;
use envd::process::ProcessClient;
use envd::reqwest::Client;
use futures::{FutureExt, StreamExt};

mod user;

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Bound for one file upload to the guest. The helper is under a megabyte over
/// vsock, so this only trips on a wedged envd, never on throughput.
/// Deadline for one envd file upload.
///
/// The helper is under a megabyte, but a clone restored from a large memory
/// image still faults pages in while it answers the request: a 5 s bound fired
/// mid-upload on a healthy guest (`upload /run/aenv/reseal-helper.2 … timed
/// out`). The enclosing deadline still fails a wedged envd.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);

// Bootstrap addresses can be reused across sandbox runtime generations. Do not
// retain connections that may belong to the previous VM assigned the same IP.
static ENVD_BOOTSTRAP_HTTP_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .expect("build envd bootstrap HTTP client")
});

#[derive(Clone)]
pub(crate) struct EnvdInstance {
    config: Configuration,
    grpc_address: String,
    access_token: Option<EnvdAccessToken>,
    live: Arc<AtomicBool>,
}

impl EnvdInstance {
    pub(crate) fn new(base_path: String, access_token: Option<EnvdAccessToken>) -> Self {
        let grpc_address = base_path.clone();
        Self {
            // Share client configuration without retaining bootstrap TCP
            // connections across sandbox runtime generations.
            config: Configuration {
                base_path,
                user_agent: None,
                client: ENVD_BOOTSTRAP_HTTP_CLIENT.clone(),
                basic_auth: None,
                oauth_access_token: None,
                bearer_access_token: None,
                api_key: access_token.as_ref().map(|token| ApiKey {
                    prefix: None,
                    key: token.expose().to_owned(),
                }),
            },
            grpc_address,
            access_token,
            live: Arc::new(AtomicBool::new(true)),
        }
    }

    fn ensure_live(&self) -> Result<()> {
        if self.live.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(anyhow!("sandbox runtime is no longer active"))
        }
    }

    pub(crate) fn invalidate(&self) {
        self.live.store(false, Ordering::Release);
    }

    /// Create a new gRPC `ProcessClient` connected to the envd daemon.
    #[tracing::instrument(skip(self), fields(grpc_address = %self.grpc_address))]
    pub(crate) async fn process_client(&self) -> Result<ProcessClient> {
        self.ensure_live()?;
        trace!(grpc_address = %self.grpc_address, "connecting envd process client");
        let client = ProcessClient::connect(
            &self.grpc_address,
            self.access_token.as_ref().map(EnvdAccessToken::expose),
        )
        .await
        .context("failed to connect process client")?;
        trace!("connected to envd process client");
        Ok(client)
    }

    /// Create a new gRPC `FilesystemClient` connected to the envd daemon.
    #[tracing::instrument(skip(self), fields(grpc_address = %self.grpc_address))]
    pub(crate) async fn filesystem_client(&self) -> Result<FilesystemClient> {
        self.ensure_live()?;
        trace!(grpc_address = %self.grpc_address, "connecting envd filesystem client");
        let client = FilesystemClient::connect(
            &self.grpc_address,
            self.access_token.as_ref().map(EnvdAccessToken::expose),
        )
        .await
        .context("failed to connect filesystem client")?;
        trace!("connected to envd filesystem client");
        Ok(client)
    }

    /// Upload `contents` to `remote_path` in the guest as root.
    ///
    /// envd writes the file with its own mode (0644) and answers successful
    /// multipart uploads with a text/plain body, so only the status is
    /// checked. Callers that need an executable or a private file adjust the
    /// mode afterwards. Takes `Bytes` so a large static payload is not copied
    /// per call, and bounds the whole request: this runs on the launch path,
    /// which holds the drive-owner reconcile lock.
    #[tracing::instrument(skip(self, contents), fields(bytes = contents.len()))]
    pub(crate) async fn upload_file(
        &self,
        remote_path: &str,
        contents: Cow<'static, [u8]>,
    ) -> Result<()> {
        self.ensure_live()?;
        let form = reqwest::multipart::Form::new().part(
            "file",
            reqwest::multipart::Part::bytes(contents).file_name("upload"),
        );
        let mut request = self
            .config
            .client
            .post(format!("{}/files", self.config.base_path))
            .query(&[("path", remote_path), ("username", "root")])
            .multipart(form);
        if let Some(token) = self.access_token.as_ref() {
            request = request.header("X-Access-Token", token.expose());
        }
        let send = request.send();
        let response = tokio::time::timeout(UPLOAD_TIMEOUT, send)
            .await
            .with_context(|| format!("upload {remote_path} to the sandbox timed out"))?
            .with_context(|| format!("upload {remote_path} to the sandbox"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            bail!("uploading {remote_path} to the sandbox failed with {status}: {body}");
        }
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    pub(crate) async fn wait_for_ready(
        &self,
        timeout: Duration,
        retry_interval: Duration,
    ) -> Result<()> {
        debug!(
            base_path = %self.config.base_path,
            timeout_ms = timeout.as_millis(),
            retry_interval_ms = retry_interval.as_millis(),
            "waiting for envd"
        );
        let start = std::time::Instant::now();

        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Err(anyhow!("timed out waiting for envd"));
            }

            let remaining = timeout - elapsed;
            let probe_timeout = std::cmp::min(HEALTH_PROBE_TIMEOUT, remaining);
            match tokio::time::timeout(probe_timeout, default_api::health_get(&self.config)).await {
                Ok(Ok(_)) => {
                    debug!(base_path = %self.config.base_path, "envd started successfully");
                    return Ok(());
                }
                Ok(Err(error)) => {
                    trace!(%error, "envd health probe failed");
                }
                Err(_) => {
                    trace!(
                        timeout_ms = probe_timeout.as_millis(),
                        "envd health probe timed out"
                    );
                }
            }

            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(anyhow!("timed out waiting for envd"));
            }
            sleep(std::cmp::min(retry_interval, remaining)).await;
        }
    }

    #[tracing::instrument(skip(self, env_vars))]
    pub(crate) async fn init(
        &self,
        env_vars: Option<HashMap<String, String>>,
        default_workdir: Option<String>,
        default_user: Option<String>,
    ) -> Result<()> {
        let default_user = match default_user {
            Some(user) if user::needs_resolution(&user) => {
                // Authenticate this runtime first, including after restore.
                // Account setup runs before the sandbox becomes available.
                self.post_init(None, Some("/".to_owned()), Some("root".to_owned()))
                    .await?;
                Some(
                    tokio::time::timeout(Duration::from_secs(30), self.resolve_default_user(&user))
                        .await
                        .context("timed out resolving Dockerfile USER")??,
                )
            }
            user => user,
        };
        self.post_init(env_vars, default_workdir, default_user)
            .await
    }

    /// Hand a restored guest over to this instance's token.
    ///
    /// A clone wakes up with its source sandbox's envd state, which accepts
    /// only `held`. This `init` authenticates as `held` and carries this
    /// instance's token in the body, which envd installs; every later call,
    /// including the full [`init`](Self::init), then authenticates as this
    /// instance.
    pub(crate) async fn adopt_restored_guest(&self, held: &EnvdAccessToken) -> Result<()> {
        if self.access_token.as_ref().map(EnvdAccessToken::expose) == Some(held.expose()) {
            return Ok(());
        }
        let mut installer = self.clone();
        installer.config.api_key = Some(ApiKey {
            prefix: None,
            key: held.expose().to_owned(),
        });
        installer
            .post_init(None, None, None)
            .await
            .context("install this sandbox's envd token in the restored guest")
    }

    async fn post_init(
        &self,
        env_vars: Option<HashMap<String, String>>,
        default_workdir: Option<String>,
        default_user: Option<String>,
    ) -> Result<()> {
        debug!(has_env_vars = env_vars.is_some(), "initializing envd");
        let now = chrono::Utc::now().fixed_offset();
        let init_post_request = InitPostRequest {
            access_token: self
                .access_token
                .as_ref()
                .map(|token| token.expose().to_owned()),
            env_vars,
            default_workdir,
            default_user,
            timestamp: Some(now),
            ..Default::default()
        };
        default_api::init_post(&self.config, Some(init_post_request)).await?;
        debug!("envd initialized");
        Ok(())
    }
}

/// Calls the orchestrator makes into a running guest through envd.
///
/// `SandboxBackend::envd` hands this out under the runtime lock, and callers
/// make the call after releasing it. A new guest call only needs a method here
/// and its `EnvdInstance` implementation.
#[async_trait]
pub trait EnvdApi: Send + Sync {
    async fn metrics(&self) -> Result<GuestMetric>;

    #[allow(clippy::too_many_arguments)]
    async fn logs(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
        limit: usize,
        backward: bool,
        level: Option<LogLevel>,
        search: Option<String>,
    ) -> Result<Vec<SandboxLogEntry>>;
}

#[async_trait]
impl EnvdApi for EnvdInstance {
    async fn metrics(&self) -> Result<GuestMetric> {
        self.ensure_live()?;
        let raw = default_api::metrics_get(&self.config).await?;
        raw.try_into()
    }

    #[allow(clippy::too_many_arguments)]
    async fn logs(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
        limit: usize,
        backward: bool,
        level: Option<LogLevel>,
        search: Option<String>,
    ) -> Result<Vec<SandboxLogEntry>> {
        self.ensure_live()?;
        let mut client = self.filesystem_client().boxed().await?;
        let mut request = tonic::Request::new(ListDirRequest {
            path: LOG_DIRECTORY.into(),
            depth: 1,
        });
        request.metadata_mut().insert(
            "authorization",
            tonic::metadata::MetadataValue::from_static("Basic cm9vdDo="),
        );
        let entries = match client.list_dir(request).boxed().await {
            Ok(response) => response.into_inner().entries,
            Err(e) if e.code() == tonic::Code::NotFound => Vec::new(),
            Err(e) => return Err(e).context("list guest log files"),
        };
        let mut names: Vec<_> = entries
            .into_iter()
            .filter(|e| e.r#type == FileType::File as i32 && is_log_filename(&e.name))
            .map(|e| e.name)
            .collect();
        names.sort();
        names.dedup();
        ensure!(names.len() <= 32, "too many guest log files");

        let mut stat_request = tonic::Request::new(StatRequest {
            path: ENVD_STDERR_PATH.into(),
        });
        stat_request.metadata_mut().insert(
            "authorization",
            tonic::metadata::MetadataValue::from_static("Basic cm9vdDo="),
        );
        let stderr_timestamp = match client.stat(stat_request).boxed().await {
            Ok(response) => response
                .into_inner()
                .entry
                .and_then(|entry| entry.modified_time)
                .and_then(|timestamp| {
                    u32::try_from(timestamp.nanos).ok().and_then(|nanos| {
                        chrono::DateTime::from_timestamp(timestamp.seconds, nanos)
                    })
                }),
            Err(error) if error.code() == tonic::Code::NotFound => None,
            Err(error) => return Err(error).context("stat guest envd stderr log"),
        };

        let mut sources: Vec<_> = names
            .into_iter()
            .map(|name| (format!("{LOG_DIRECTORY}/{name}"), None))
            .collect();
        if let Some(timestamp) = stderr_timestamp {
            sources.push((ENVD_STDERR_PATH.into(), Some(timestamp)));
        }

        let mut page = LogPage::new(start, end, limit, backward, level, search);
        let mut total = 0;
        for (path, fallback_timestamp) in sources {
            self.ensure_live()?;
            let mut request = self
                .config
                .client
                .get(format!("{}/files", self.config.base_path))
                .query(&[("path", path), ("username", "root".into())]);
            if let Some(token) = self.access_token.as_ref() {
                request = request.header("X-Access-Token", token.expose());
            }
            let response = request.send().await?;
            if response.status() == 404 {
                continue;
            }
            let response = response.error_for_status()?;
            let mut stream = response.bytes_stream();
            let mut decoder = fallback_timestamp.map_or_else(LogDecoder::default, |timestamp| {
                LogDecoder::with_fallback(
                    timestamp,
                    LogLevel::Error,
                    BTreeMap::from([
                        ("logger".into(), "envd".into()),
                        ("source".into(), "stderr".into()),
                    ]),
                )
            });
            while let Some(chunk) = stream.next().await {
                self.ensure_live()?;
                let chunk = chunk?;
                total += chunk.len();
                ensure!(total <= MAX_LOG_BYTES, "guest logs exceed query size limit");
                for bytes in chunk.chunks(8192) {
                    for entry in decoder.feed(bytes)? {
                        page.push(entry);
                    }
                }
            }
        }
        self.ensure_live()?;
        Ok(page.finish())
    }
}

const LOG_DIRECTORY: &str = "/var/log/agentenv/envd";
const ENVD_STDERR_PATH: &str = "/var/log/agentenv/envd.stderr.log";

fn is_log_filename(name: &str) -> bool {
    name == "current"
        || (name.len() == 27
            && name.starts_with('@')
            && name.ends_with(".s")
            && name.as_bytes()[1..25].iter().all(u8::is_ascii_hexdigit))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    async fn capture_init_request(
        State(sender): State<mpsc::Sender<(HeaderMap, Value)>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> StatusCode {
        sender.send((headers, body)).await.unwrap();
        StatusCode::NO_CONTENT
    }

    #[tokio::test]
    async fn sandbox_metrics_uses_guest_auth_and_rejects_invalidated_runtime() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let token = crate::sandbox::SandboxAccessTokenGenerator::new("metrics-test-seed")?
            .generate(crate::types::SandboxId::new());
        let expected_token = token.clone();
        let app = Router::new().route(
            "/metrics",
            get(move |headers: HeaderMap| async move {
                assert_eq!(headers["x-access-token"], expected_token.expose());
                Json(serde_json::json!({
                    "ts": 1700000000, "cpu_count": 2, "cpu_used_pct": 25.0,
                    "mem_used": 4000000000i64, "mem_total": 8000000000i64,
                    "mem_cache": 3000000000i64, "disk_used": 9000000000i64,
                    "disk_total": 20000000000i64
                }))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let envd = EnvdInstance::new(format!("http://{address}"), Some(token));
        let sample = envd.metrics().await?;
        assert_eq!(sample.cpu_used_pct, 25.0);
        assert_eq!(sample.disk_used, 9000000000);
        assert_eq!(sample.disk_total, 20000000000);
        envd.invalidate();
        assert!(envd.metrics().await.is_err());
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn upload_file_posts_the_bytes_as_root_with_the_access_token() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (sender, mut receiver) = mpsc::channel(1);
        let app = Router::new()
            .route(
                "/files",
                post(
                    |State(sender): State<mpsc::Sender<(HeaderMap, String, Vec<u8>)>>,
                     Query(query): Query<HashMap<String, String>>,
                     headers: HeaderMap,
                     mut multipart: axum::extract::Multipart| async move {
                        let mut uploaded = Vec::new();
                        while let Some(field) = multipart.next_field().await.unwrap() {
                            uploaded = field.bytes().await.unwrap().to_vec();
                        }
                        sender
                            .send((
                                headers,
                                format!("{}|{}", query["path"], query["username"]),
                                uploaded,
                            ))
                            .await
                            .unwrap();
                        // envd answers a successful multipart upload with a
                        // text/plain JSON body, not application/json.
                        (StatusCode::OK, Json(serde_json::json!({})))
                    },
                ),
            )
            .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024))
            .with_state(sender);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let token = crate::sandbox::SandboxAccessTokenGenerator::new("envd-upload-test-seed")?
            .generate(crate::types::SandboxId::new());
        let envd = EnvdInstance::new(format!("http://{address}"), Some(token.clone()));
        let payload = vec![0x7f; 1024 * 1024];

        envd.upload_file("/run/aenv/reseal-helper", Cow::Owned(payload.clone()))
            .await?;

        let (headers, query, uploaded) = receiver.recv().await.expect("captured upload");
        assert_eq!(headers["x-access-token"], token.expose());
        assert_eq!(query, "/run/aenv/reseal-helper|root");
        assert_eq!(uploaded, payload, "the multipart body carries the bytes");
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_restored_envd_accepts_init_only_from_the_source_token() -> Result<()> {
        // Model upstream envd: every route, `/init` included, authenticates
        // with whatever token is installed, and `init` installs the token in
        // its body. A restored guest still holds the SOURCE sandbox's token,
        // so a clone must hand it over before `init` or any upload works.
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let source_token = crate::sandbox::SandboxAccessTokenGenerator::new("source-seed")?
            .generate(crate::types::SandboxId::new());
        let clone_token = crate::sandbox::SandboxAccessTokenGenerator::new("clone-seed")?
            .generate(crate::types::SandboxId::new());
        let installed = Arc::new(Mutex::new(source_token.expose().to_owned()));
        let installed_for_init = installed.clone();
        let installed_for_files = installed.clone();
        let app = Router::new()
            .route(
                "/init",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let installed = installed_for_init.clone();
                    async move {
                        let mut installed = installed.lock().unwrap();
                        if headers
                            .get("x-access-token")
                            .map(|value| value.to_str().unwrap_or_default())
                            != Some(installed.as_str())
                        {
                            return StatusCode::UNAUTHORIZED;
                        }
                        if let Some(token) = body["accessToken"].as_str() {
                            *installed = token.to_owned();
                        }
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/files",
                post(move |headers: HeaderMap| {
                    let installed = installed_for_files.clone();
                    async move {
                        let expected = installed.lock().unwrap().clone();
                        if headers
                            .get("x-access-token")
                            .map(|value| value.to_str().unwrap_or_default())
                            != Some(expected.as_str())
                        {
                            return (StatusCode::UNAUTHORIZED, "invalid token".to_string());
                        }
                        (StatusCode::OK, "{}".to_string())
                    }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024));
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let envd = EnvdInstance::new(format!("http://{address}"), Some(clone_token.clone()));

        // The old order: upload (the reseal helper) before init.
        let error = envd
            .upload_file("/run/aenv/reseal-helper.1", Cow::Borrowed(b"helper"))
            .await
            .expect_err("a restored envd rejects the clone token before init");
        assert!(
            error.to_string().contains("401"),
            "the failure surfaces the rejection: {error}"
        );

        // Init with the clone's own token is what restores used to send.
        let error = envd
            .init(None, None, None)
            .await
            .expect_err("a restored envd rejects init under the clone token");
        assert!(
            error.to_string().contains("401"),
            "init surfaces the rejection: {error}"
        );

        // The handover authenticates as the source and installs the clone
        // token; init and uploads then work under the clone token.
        envd.adopt_restored_guest(&source_token).await?;
        envd.init(None, None, None).await?;
        envd.upload_file("/run/aenv/reseal-helper.1", Cow::Borrowed(b"helper"))
            .await?;
        assert_eq!(*installed.lock().unwrap(), clone_token.expose());

        // A different token is still rejected after init.
        let other = crate::sandbox::SandboxAccessTokenGenerator::new("other-seed")?
            .generate(crate::types::SandboxId::new());
        let other_envd = EnvdInstance::new(format!("http://{address}"), Some(other));
        assert!(other_envd
            .upload_file("/run/aenv/x", Cow::Borrowed(b"x"))
            .await
            .is_err());

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn upload_file_reports_a_non_success_status() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = Router::new().route(
            "/files",
            post(|_multipart: axum::extract::Multipart| async move {
                (StatusCode::INSUFFICIENT_STORAGE, "no space")
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let envd = EnvdInstance::new(format!("http://{address}"), None);

        let error = envd
            .upload_file("/run/aenv/reseal-helper", Cow::Borrowed(b"x"))
            .await
            .unwrap_err();

        assert!(
            error.to_string().contains("507"),
            "error names the status: {error}"
        );
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn init_sends_access_token_in_header_and_body() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (sender, mut receiver) = mpsc::channel(1);
        let app = Router::new()
            .route("/init", post(capture_init_request))
            .with_state(sender);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let token = crate::sandbox::SandboxAccessTokenGenerator::new("envd-init-test-seed")?
            .generate(crate::types::SandboxId::new());
        let envd = EnvdInstance::new(format!("http://{address}"), Some(token.clone()));

        envd.init(None, None, None).await?;

        let (headers, body) = receiver.recv().await.expect("captured init request");
        assert_eq!(headers["x-access-token"], token.expose());
        assert_eq!(body["accessToken"], token.expose());
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn init_resolves_numeric_default_user_and_preserves_image_environment() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (sender, mut receiver) = mpsc::channel(2);
        let token = crate::sandbox::SandboxAccessTokenGenerator::new("numeric-user-test-seed")?
            .generate(crate::types::SandboxId::new());
        let file_token = token.clone();
        let app = Router::new()
            .route("/init", post(capture_init_request))
            .route("/files", get(move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(headers["x-access-token"], file_token.expose());
                assert_eq!(query["path"], "/etc/passwd");
                assert_eq!(query["username"], "root");
                b"root:x:0:0:r\xffot:/root:/bin/sh\nother:x:1000:1000:\xff:/home/other:/bin/sh\n".to_vec()
            }))
            .with_state(sender);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let envd = EnvdInstance::new(format!("http://{address}"), Some(token.clone()));
        envd.init(
            Some(HashMap::from([("HOME".to_owned(), "/app".to_owned())])),
            Some("/work".to_owned()),
            Some("0".to_owned()),
        )
        .await?;
        let (headers, bootstrap) = receiver.recv().await.unwrap();
        assert_eq!(headers["x-access-token"], token.expose());
        assert_eq!(bootstrap["accessToken"], token.expose());
        let (_, body) = receiver.recv().await.unwrap();
        assert_eq!(body["defaultUser"], "root");
        assert_eq!(body["defaultWorkdir"], "/work");
        assert_eq!(body["envVars"]["HOME"], "/app");
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn readiness_deadline_bounds_a_hung_health_probe() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await?;
            std::future::pending::<()>().await;
            #[allow(unreachable_code)]
            Ok::<_, anyhow::Error>(())
        });
        let envd = EnvdInstance::new(format!("http://{address}"), None);
        let deadline = Duration::from_millis(50);
        let started = Instant::now();

        let error = envd
            .wait_for_ready(deadline, Duration::from_millis(1))
            .await
            .expect_err("hung health probe should reach the readiness deadline");

        server.abort();
        assert!(error.to_string().contains("timed out waiting for envd"));
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[tokio::test]
    async fn invalidated_runtime_rejects_new_envd_clients() {
        let envd = EnvdInstance::new("http://127.0.0.1:1".to_owned(), None);
        let stale = envd.clone();
        envd.invalidate();

        assert!(stale.process_client().await.is_err());
        assert!(stale.filesystem_client().await.is_err());
    }
    #[tokio::test]
    async fn sandbox_logs_guest_fetch_auth_filter_and_failure() -> Result<()> {
        use crate::sandbox::SandboxAccessTokenGenerator;
        use axum::{
            body::Body,
            extract::Query,
            http::{HeaderMap, StatusCode},
            response::Response,
            routing::{get, post},
            Router,
        };
        use envd::filesystem::{EntryInfo, ListDirResponse, StatResponse};
        use prost::Message;
        use std::{
            collections::HashMap,
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let token = SandboxAccessTokenGenerator::new("logs-test-seed")?
            .generate(crate::types::SandboxId::new());
        let fail = Arc::new(AtomicBool::new(false));
        let app = Router::new().route("/filesystem.Filesystem/ListDir", post({
            let token = token.clone();
            move |headers: HeaderMap| {
                let token = token.clone();
                async move {
                    assert_eq!(headers["x-access-token"], token.expose());
                    assert_eq!(headers["authorization"], "Basic cm9vdDo=");
                    let bytes = ListDirResponse { entries: vec![EntryInfo { name: "current".into(), r#type: FileType::File as i32, ..Default::default() }] }.encode_to_vec();
                    let mut frame = vec![0];
                    frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                    frame.extend_from_slice(&bytes);
                    let mut trailers = HeaderMap::new();
                    trailers.insert("grpc-status", "0".parse().unwrap());
                    let frames = futures::stream::iter([
                        Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(bytes::Bytes::from(frame))),
                        Ok(hyper::body::Frame::trailers(trailers)),
                    ]);
                    Response::builder().header("content-type", "application/grpc")
                        .body(Body::new(http_body_util::StreamBody::new(frames))).unwrap()
                }
            }
        }))
        .route("/filesystem.Filesystem/Stat", post({
            let token = token.clone();
            move |headers: HeaderMap| {
                let token = token.clone();
                async move {
                    assert_eq!(headers["x-access-token"], token.expose());
                    assert_eq!(headers["authorization"], "Basic cm9vdDo=");
                    let now = chrono::Utc::now();
                    let bytes = StatResponse {
                        entry: Some(EntryInfo {
                            name: "envd.stderr.log".into(),
                            path: ENVD_STDERR_PATH.into(),
                            r#type: FileType::File as i32,
                            modified_time: Some(prost_types::Timestamp {
                                seconds: now.timestamp(),
                                nanos: now.timestamp_subsec_nanos() as i32,
                            }),
                            ..Default::default()
                        }),
                    }
                    .encode_to_vec();
                    let mut frame = vec![0];
                    frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                    frame.extend_from_slice(&bytes);
                    let mut trailers = HeaderMap::new();
                    trailers.insert("grpc-status", "0".parse().unwrap());
                    let frames = futures::stream::iter([
                        Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(bytes::Bytes::from(frame))),
                        Ok(hyper::body::Frame::trailers(trailers)),
                    ]);
                    Response::builder()
                        .header("content-type", "application/grpc")
                        .body(Body::new(http_body_util::StreamBody::new(frames)))
                        .unwrap()
                }
            }
        }))
        .route("/files", get({
            let token = token.clone();
            let fail = fail.clone();
            move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| {
                let token = token.clone(); let fail = fail.clone();
                async move {
                    assert_eq!(headers["x-access-token"], token.expose());
                    assert_eq!(query["username"], "root");
                    if fail.load(Ordering::SeqCst) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, String::new());
                    }
                    if query["path"] == ENVD_STDERR_PATH {
                        return (StatusCode::OK, "fatal envd failure\n".to_owned());
                    }
                    assert_eq!(query["path"], "/var/log/agentenv/envd/current");
                    let now = chrono::Utc::now().to_rfc3339();
                    (StatusCode::OK, format!("{{\"timestamp\":\"{now}\",\"level\":\"info\",\"message\":\"first\",\"logger\":\"envd\"}}\n{{\"timestamp\":\"{now}\",\"level\":\"error\",\"message\":\"second\"}}\n"))
                }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let mut envd = EnvdInstance::new(format!("http://{address}"), Some(token));
        envd.config.client = envd::reqwest::Client::builder().no_proxy().build()?;
        let (start, _) = crate::sandbox::logs::log_query_window(None, true);
        let end = chrono::DateTime::<chrono::Utc>::MAX_UTC;
        let page = envd
            .logs(start, end, 10, true, Some(LogLevel::Error), None)
            .boxed()
            .await?;
        assert_eq!(page.len(), 2);
        assert!(page.iter().any(|entry| entry.message == "second"));
        let stderr = page
            .iter()
            .find(|entry| entry.message == "fatal envd failure")
            .expect("envd stderr log entry");
        assert_eq!(stderr.level, LogLevel::Error);
        assert_eq!(stderr.fields["source"], "stderr");
        fail.store(true, Ordering::SeqCst);
        assert!(envd
            .logs(start, end, 1, true, Some(LogLevel::Error), None,)
            .boxed()
            .await
            .is_err());
        envd.invalidate();
        assert!(envd
            .logs(start, end, 1, true, Some(LogLevel::Error), None)
            .boxed()
            .await
            .is_err());
        server.abort();
        Ok(())
    }

    #[test]
    fn guest_log_names_cannot_escape_directory() {
        assert!(is_log_filename("current"));
        assert!(is_log_filename("@4000000069a0000000000000.s"));
        for name in [
            "../current",
            "/etc/shadow",
            "config",
            "@4000000069a0000000000000.u",
            "@../../../../etc/shadow.s",
        ] {
            assert!(!is_log_filename(name));
        }
    }
}
