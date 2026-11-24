//! OTLP trace export for AgentENV lifecycle spans.
//!
//! The server holds a [`TraceExporter`] only when `[observability.tracing]` is
//! enabled. Its [`TraceExporter::layer`] joins the `tracing` subscriber; when
//! tracing is off no layer is installed, so spans cost nothing beyond what the
//! log layers already pay.
//!
//! Sampling is `ParentBased(root = TraceIdRatio(root_ratio))`: a request that
//! carries a sampled W3C `traceparent` is exported, one with an unsampled
//! parent is not, and one with no parent follows `root_ratio`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{ensure, Context as _, Result};
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry::{Context as OtelContext, Key, KeyValue, Value};
use opentelemetry_http::HeaderExtractor;
use opentelemetry_otlp::{
    Protocol, SpanExporter as OtlpSpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Sampler, SdkTracer, SdkTracerProvider, TracerProviderBuilder};
use opentelemetry_sdk::Resource;
use tracing::{Level, Metadata, Span};
use tracing_opentelemetry::{OpenTelemetryLayer, OpenTelemetrySpanExt};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Layer;

/// How long [`TraceExporter::shutdown`] waits for the final batch to flush.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Set once an exporter exists in this process, so lifecycle code can skip
/// building attribute values nobody will read.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Escapes literal `%` as `%25` in a TOML-configured header value.
///
/// `opentelemetry_otlp`'s `WithHttpConfig::with_headers` percent-decodes
/// every value it is given (it calls `url_decode` and falls back to the
/// original string only when decoding fails), so a header written in TOML as
/// `key%2Fsuffix` would otherwise reach the collector as `key/suffix`. This
/// escapes any `%` first so a round trip through that decoder reproduces the
/// value as written in `[observability.tracing]`.
fn escape_header_value(value: &str) -> String {
    value.replace('%', "%25")
}

/// What the exporter needs from `[observability.tracing]`.
#[derive(Debug, Clone)]
pub struct TracingSettings {
    /// Full OTLP/HTTP traces URL. When unset the standard `OTEL_EXPORTER_OTLP_*`
    /// environment variables, then the OTLP default, decide.
    pub otlp_endpoint: Option<String>,
    /// Extra request headers, such as `Authorization` for a direct-to-backend export.
    pub headers: BTreeMap<String, String>,
    /// Share of root traces to record when a request carries no sampled parent.
    pub root_ratio: f64,
    /// Resource `service.name`.
    pub service_name: String,
    /// Resource `host.id`, when known.
    pub host_id: Option<String>,
}

impl TracingSettings {
    fn validate(&self) -> Result<()> {
        ensure!(
            (0.0..=1.0).contains(&self.root_ratio),
            "tracing.root_ratio must be between 0 and 1, got {}",
            self.root_ratio
        );
        ensure!(
            !self.service_name.trim().is_empty(),
            "tracing.service_name must not be empty"
        );
        Ok(())
    }

    fn resource(&self) -> Resource {
        // `Resource::builder` also reads `OTEL_RESOURCE_ATTRIBUTES`; the
        // attributes below win on conflict.
        let mut attributes = vec![KeyValue::new("service.name", self.service_name.clone())];
        if let Some(host_id) = &self.host_id {
            attributes.push(KeyValue::new("host.id", host_id.clone()));
        }
        Resource::builder().with_attributes(attributes).build()
    }
}

/// A running trace pipeline: the sampler, the batching span processor and the
/// exporter behind it.
pub struct TraceExporter {
    provider: SdkTracerProvider,
    tracer: SdkTracer,
}

impl TraceExporter {
    /// Exports over OTLP/HTTP protobuf with a batching processor.
    pub fn otlp(settings: &TracingSettings) -> Result<Self> {
        settings.validate()?;
        let mut builder = OtlpSpanExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary);
        if let Some(endpoint) = settings.otlp_endpoint.as_deref() {
            builder = builder.with_endpoint(endpoint);
        }
        if !settings.headers.is_empty() {
            builder = builder.with_headers(
                settings
                    .headers
                    .iter()
                    .map(|(name, value)| (name.clone(), escape_header_value(value)))
                    .collect(),
            );
        }
        let exporter = builder.build().context("build the OTLP span exporter")?;
        Ok(Self::with_provider(
            settings,
            SdkTracerProvider::builder().with_batch_exporter(exporter),
        ))
    }

    fn with_provider(settings: &TracingSettings, builder: TracerProviderBuilder) -> Self {
        let provider = builder
            .with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(
                settings.root_ratio,
            ))))
            .with_resource(settings.resource())
            .build();
        let tracer = provider.tracer("agentenv");
        ACTIVE.store(true, Ordering::Relaxed);
        Self { provider, tracer }
    }

    /// The `tracing` layer that feeds this exporter. Only `agentenv*` targets
    /// reach it: spans at INFO and above, and events at WARN and above (they
    /// become span events).
    pub fn layer<S>(&self) -> impl Layer<S> + Send + Sync + 'static
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        OpenTelemetryLayer::new(self.tracer.clone())
            .with_location(false)
            .with_threads(false)
            .with_tracked_inactivity(false)
            .with_filter(filter_fn(exported as fn(&Metadata<'_>) -> bool))
    }

    /// Flushes pending spans and stops the exporter.
    pub fn shutdown(&self) -> Result<()> {
        self.provider
            .shutdown_with_timeout(SHUTDOWN_TIMEOUT)
            .context("flush and stop the trace exporter")
    }
}

impl Drop for TraceExporter {
    fn drop(&mut self) {
        // A second shutdown reports "already shut down"; there is nothing to do about it.
        let _ = self.provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
    }
}

fn exported(metadata: &Metadata<'_>) -> bool {
    metadata.target().starts_with("agentenv")
        && if metadata.is_span() {
            *metadata.level() <= Level::INFO
        } else {
            *metadata.level() <= Level::WARN
        }
}

/// True once this process has an exporter. Lifecycle code checks it before
/// formatting attribute values.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Makes the trace a request carries the parent of `span`.
///
/// Reads W3C `traceparent` and `tracestate`. A request without a valid
/// `traceparent` leaves `span` a root. Must run before `span` is entered.
pub fn adopt_remote_parent(span: &Span, headers: &http::HeaderMap) {
    if !is_active() {
        return;
    }
    let parent = TraceContextPropagator::new().extract(&HeaderExtractor(headers));
    if !parent.span().span_context().is_valid() {
        return;
    }
    if let Err(error) = span.set_parent(parent) {
        tracing::debug!(target: "agentenv::observability", %error, "ignoring the request's trace context");
    }
}

/// The OpenTelemetry context of `span`, for a task that outlives it.
///
/// A detached task that starts its own root span and passes this to
/// [`adopt_parent_context`] joins the trace without holding `span` open.
pub fn context_of(span: &Span) -> Option<OtelContext> {
    is_active().then(|| span.context())
}

/// Makes `parent` the parent of `span`; see [`context_of`].
///
/// A context whose span is invalid (disabled tracing, no carrier) is ignored,
/// so callers do not have to check before adopting.
pub fn adopt_parent_context(span: &Span, parent: OtelContext) {
    if !parent.span().span_context().is_valid() {
        return;
    }
    if let Err(error) = span.set_parent(parent) {
        tracing::debug!(target: "agentenv::observability", %error, "ignoring the parent trace context");
    }
}

/// Sets an attribute on `span` that its declared fields do not cover.
pub fn set_attribute(span: &Span, key: impl Into<Key>, value: impl Into<Value>) {
    if is_active() {
        span.set_attribute(key, value);
    }
}

/// An in-memory exporter that tests assert on.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use std::collections::HashMap;

    use opentelemetry::trace::{SpanId, TraceId};
    use opentelemetry_sdk::trace::InMemorySpanExporter;

    use super::*;

    /// A finished span as the exporter saw it.
    #[derive(Debug, Clone)]
    pub struct ExportedSpan {
        pub name: String,
        pub trace_id: TraceId,
        pub span_id: SpanId,
        pub parent_span_id: SpanId,
        pub attributes: HashMap<String, String>,
    }

    /// A [`TraceExporter`] that keeps its spans in memory and exports each as it ends.
    pub struct InMemoryTracing {
        exporter: TraceExporter,
        spans: InMemorySpanExporter,
    }

    impl InMemoryTracing {
        pub fn new(root_ratio: f64) -> Self {
            let spans = InMemorySpanExporter::default();
            let settings = TracingSettings {
                otlp_endpoint: None,
                headers: BTreeMap::new(),
                root_ratio,
                service_name: "agentenv-test".to_owned(),
                host_id: None,
            };
            let exporter = TraceExporter::with_provider(
                &settings,
                SdkTracerProvider::builder().with_simple_exporter(spans.clone()),
            );
            Self { exporter, spans }
        }

        /// The layer to put on the subscriber under test.
        pub fn layer<S>(&self) -> impl Layer<S> + Send + Sync + 'static
        where
            S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
        {
            self.exporter.layer()
        }

        /// Every span exported so far, oldest first.
        pub fn spans(&self) -> Vec<ExportedSpan> {
            self.spans
                .get_finished_spans()
                .expect("in-memory spans are readable")
                .into_iter()
                .map(|span| ExportedSpan {
                    name: span.name.into_owned(),
                    trace_id: span.span_context.trace_id(),
                    span_id: span.span_context.span_id(),
                    parent_span_id: span.parent_span_id,
                    attributes: span
                        .attributes
                        .into_iter()
                        .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                        .collect(),
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, HeaderValue};
    use tracing_subscriber::layer::SubscriberExt;

    use super::testing::InMemoryTracing;
    use super::*;

    const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const PARENT_ID: &str = "00f067aa0ba902b7";

    fn headers(flags: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "traceparent",
            HeaderValue::from_str(&format!("00-{TRACE_ID}-{PARENT_ID}-{flags}")).unwrap(),
        );
        headers
    }

    fn request_span(headers: &HeaderMap) -> Span {
        let span = tracing::info_span!(target: "agentenv::test", "request");
        adopt_remote_parent(&span, headers);
        span
    }

    #[test]
    fn a_sampled_parent_is_exported_under_its_trace() {
        let tracing = InMemoryTracing::new(0.0);
        let subscriber = tracing_subscriber::registry().with(tracing.layer());
        tracing::subscriber::with_default(subscriber, || {
            let span = request_span(&headers("01"));
            let _entered = span.enter();
            let _child = tracing::info_span!(target: "agentenv::test", "child").entered();
        });

        let spans = tracing.spans();
        assert_eq!(spans.len(), 2, "{spans:?}");
        let child = &spans[0];
        let request = &spans[1];
        assert_eq!(request.trace_id.to_string(), TRACE_ID);
        assert_eq!(request.parent_span_id.to_string(), PARENT_ID);
        assert_eq!(child.trace_id, request.trace_id);
        assert_eq!(child.parent_span_id, request.span_id);
    }

    #[test]
    fn an_unsampled_parent_is_not_exported() {
        let tracing = InMemoryTracing::new(1.0);
        let subscriber = tracing_subscriber::registry().with(tracing.layer());
        tracing::subscriber::with_default(subscriber, || {
            let span = request_span(&headers("00"));
            let _entered = span.enter();
            let _child = tracing::info_span!(target: "agentenv::test", "child").entered();
        });
        assert!(tracing.spans().is_empty());
    }

    #[test]
    fn no_parent_follows_the_root_ratio() {
        for (ratio, exported) in [(0.0, 0), (1.0, 2)] {
            let tracing = InMemoryTracing::new(ratio);
            let subscriber = tracing_subscriber::registry().with(tracing.layer());
            tracing::subscriber::with_default(subscriber, || {
                let span = request_span(&HeaderMap::new());
                let _entered = span.enter();
                let _child = tracing::info_span!(target: "agentenv::test", "child").entered();
            });
            assert_eq!(tracing.spans().len(), exported, "ratio {ratio}");
        }
    }

    #[test]
    fn other_targets_and_verbose_spans_are_not_exported() {
        let tracing = InMemoryTracing::new(1.0);
        let subscriber = tracing_subscriber::registry().with(tracing.layer());
        tracing::subscriber::with_default(subscriber, || {
            let _other = tracing::info_span!(target: "hyper::proto", "other").entered();
            let _debug = tracing::debug_span!(target: "agentenv::test", "debug").entered();
        });
        assert!(tracing.spans().is_empty());
    }

    #[test]
    fn settings_reject_a_ratio_outside_zero_to_one() {
        let settings = TracingSettings {
            otlp_endpoint: None,
            headers: BTreeMap::new(),
            root_ratio: 1.5,
            service_name: "agentenv".to_owned(),
            host_id: None,
        };
        assert!(settings.validate().is_err());
    }

    #[test]
    fn escape_header_value_escapes_literal_percent_signs() {
        assert_eq!(escape_header_value("key/suffix"), "key/suffix");
        assert_eq!(escape_header_value("key%2Fsuffix"), "key%252Fsuffix");
        assert_eq!(escape_header_value("%"), "%25");
        assert_eq!(escape_header_value("%25"), "%2525");
    }

    #[test]
    fn a_percent_escaped_header_reaches_the_collector_literally() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;

        // A minimal collector: accept one connection, capture its header
        // block, then answer with an empty success body.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind collector socket");
        let addr = listener.local_addr().expect("collector socket address");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set collector read timeout");
            let mut received = Vec::new();
            let mut chunk = [0u8; 4096];
            while !received.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => received.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
            let _ = tx.send(String::from_utf8_lossy(&received).into_owned());
        });

        let mut headers = BTreeMap::new();
        headers.insert("x-collector-key".to_owned(), "value%2Fsuffix".to_owned());
        let settings = TracingSettings {
            otlp_endpoint: Some(format!("http://{addr}/v1/traces")),
            headers,
            root_ratio: 1.0,
            service_name: "agentenv-test".to_owned(),
            host_id: None,
        };
        let exporter = TraceExporter::otlp(&settings).expect("build the OTLP exporter");
        let subscriber = tracing_subscriber::registry().with(exporter.layer());
        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!(target: "agentenv::test", "request").entered();
        });
        exporter.shutdown().expect("flush the exporter");

        let request = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the collector received a request");
        // Header names are case-insensitive on the wire; the value must match
        // exactly, or the escape test would accept a decoded variant.
        assert!(
            request.lines().any(|line| {
                let Some((name, value)) = line.split_once(':') else {
                    return false;
                };
                name.trim().eq_ignore_ascii_case("x-collector-key")
                    && value.trim() == "value%2Fsuffix"
            }),
            "collector request did not carry the literal header value: {request}"
        );
    }
}
