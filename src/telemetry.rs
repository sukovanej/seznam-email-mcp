//! Logging, plus OpenTelemetry traces and metrics over OTLP/HTTP.
//!
//! Export is off unless an OTLP endpoint is set, so a plain `serve` behaves
//! as before. The standard variables configure it:
//! - `OTEL_EXPORTER_OTLP_ENDPOINT`, e.g. `http://127.0.0.1:4318`, turns on
//!   both signals; `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` and
//!   `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` turn on one each
//! - `OTEL_TRACES_EXPORTER=none` or `OTEL_METRICS_EXPORTER=none` turns one
//!   off again, and `OTEL_SDK_DISABLED=true` turns off both
//! - the SDK reads the rest itself: `OTEL_EXPORTER_OTLP_HEADERS`,
//!   `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_TRACES_SAMPLER`,
//!   `OTEL_METRIC_EXPORT_INTERVAL` and the like
//!
//! Spans use the [`SPANS`] target. Only the OpenTelemetry layer sees it, so
//! the stderr log keeps its format and failed IMAP commands don't add log
//! lines.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::Result;
use std::pin::Pin;
use std::task::Poll;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::Response;
use http_body::{Frame, SizeHint};
use opentelemetry::metrics::Histogram;
use opentelemetry::propagation::Extractor;
use opentelemetry::trace::{Status, TracerProvider as _};
use opentelemetry::{KeyValue, global};
use opentelemetry_otlp::{MetricExporter, SpanExporter};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{Instrument, Level, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::filter::{EnvFilter, Targets};
use tracing_subscriber::prelude::*;

/// Target of every span this crate exports.
pub const SPANS: &str = "seznam_email_mcp::spans";

/// Instrumentation scope name for the tracer and the meter.
const SCOPE: &str = "seznam-email-mcp";

/// Histogram buckets in seconds. IMAP logins take a few hundred
/// milliseconds, a tag scan a few seconds, and a large send can take minutes.
const DURATION_BUCKETS: [f64; 15] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

/// Which signals to export, from the `OTEL_*` variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signals {
    pub traces: bool,
    pub metrics: bool,
}

impl Signals {
    /// `var` looks up an environment variable; tests pass a map.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| var(name).is_some_and(|v| !v.trim().is_empty());
        let is = |name: &str, value: &str| {
            var(name).is_some_and(|v| v.trim().eq_ignore_ascii_case(value))
        };
        if is("OTEL_SDK_DISABLED", "true") {
            return Self {
                traces: false,
                metrics: false,
            };
        }
        let any = set("OTEL_EXPORTER_OTLP_ENDPOINT");
        Self {
            traces: (any || set("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"))
                && !is("OTEL_TRACES_EXPORTER", "none"),
            metrics: (any || set("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"))
                && !is("OTEL_METRICS_EXPORTER", "none"),
        }
    }
}

/// The exporters, for flushing at exit.
#[must_use = "call shutdown() at exit, or the last spans and metrics are lost"]
pub struct Telemetry {
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
}

/// Sets up the stderr log (`RUST_LOG`, else `default_filter`) and, when
/// configured, OTLP export.
///
/// Call it outside the async runtime: the exporters run on their own
/// threads with a blocking HTTP client, which must not be created or dropped
/// on a runtime thread.
pub fn init(default_filter: &str) -> Result<Telemetry> {
    let signals = Signals::from_env(|name| std::env::var(name).ok());
    let resource = (signals.traces || signals.metrics).then(resource);
    // Logged once the subscriber is up.
    let mut deferred_errors = Vec::new();

    // A broken exporter turns its signal off instead of stopping the
    // server: the mailbox matters more than the telemetry.
    let tracer_provider = match &resource {
        Some(resource) if signals.traces => match SpanExporter::builder().with_http().build() {
            Ok(exporter) => Some(
                SdkTracerProvider::builder()
                    .with_batch_exporter(exporter)
                    .with_resource(resource.clone())
                    .build(),
            ),
            Err(e) => {
                deferred_errors.push(format!("OTLP span exporter: {e}; traces are off"));
                None
            }
        },
        _ => None,
    };
    let meter_provider = match &resource {
        Some(resource) if signals.metrics => match MetricExporter::builder().with_http().build() {
            Ok(exporter) => Some(
                SdkMeterProvider::builder()
                    .with_periodic_exporter(exporter)
                    .with_resource(resource.clone())
                    .build(),
            ),
            Err(e) => {
                deferred_errors.push(format!("OTLP metric exporter: {e}; metrics are off"));
                None
            }
        },
        _ => None,
    };

    let log_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into())
        .add_directive(format!("{SPANS}=off").parse()?);
    let log = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_filter(log_filter);
    let otel = tracer_provider.as_ref().map(|provider| {
        tracing_opentelemetry::layer()
            .with_tracer(provider.tracer(SCOPE))
            // Leave out busy_ns, idle_ns and thread ids: noise for spans
            // that mostly wait on the network.
            .with_tracked_inactivity(false)
            .with_threads(false)
            .with_filter(Targets::new().with_target(SPANS, Level::TRACE))
    });
    tracing_subscriber::registry().with(log).with(otel).init();

    if let Some(provider) = &tracer_provider {
        global::set_text_map_propagator(TraceContextPropagator::new());
        global::set_tracer_provider(provider.clone());
    }
    if let Some(provider) = &meter_provider {
        global::set_meter_provider(provider.clone());
    }
    for e in deferred_errors {
        tracing::error!("{e}");
    }
    if let Some(protocol) = std::env::var("OTEL_EXPORTER_OTLP_PROTOCOL")
        .ok()
        .filter(|p| p.trim() != "http/protobuf")
        && (signals.traces || signals.metrics)
    {
        tracing::warn!(
            "OTEL_EXPORTER_OTLP_PROTOCOL is {protocol:?}, but this build only exports \
             http/protobuf; point the endpoint at the collector's OTLP/HTTP port (4318)"
        );
    }
    if tracer_provider.is_some() || meter_provider.is_some() {
        tracing::info!(
            traces = tracer_provider.is_some(),
            metrics = meter_provider.is_some(),
            "exporting OpenTelemetry data over OTLP/HTTP"
        );
    }
    Ok(Telemetry {
        tracer_provider,
        meter_provider,
    })
}

/// `service.name` is `seznam-email-mcp` unless `OTEL_SERVICE_NAME` or
/// `OTEL_RESOURCE_ATTRIBUTES` names it.
fn resource() -> Resource {
    let named = std::env::var_os("OTEL_SERVICE_NAME").is_some()
        || std::env::var("OTEL_RESOURCE_ATTRIBUTES").is_ok_and(|attrs| {
            attrs
                .split(',')
                .any(|kv| kv.trim().starts_with("service.name="))
        });
    let builder = Resource::builder()
        .with_attribute(KeyValue::new("service.version", env!("CARGO_PKG_VERSION")));
    if named {
        builder.build()
    } else {
        builder.with_service_name(SCOPE).build()
    }
}

impl Telemetry {
    /// Flush what's buffered and stop the exporters. Call it after the
    /// async runtime is gone.
    pub fn shutdown(self) {
        if let Some(provider) = self.tracer_provider
            && let Err(e) = provider.shutdown()
        {
            tracing::warn!("flushing spans: {e}");
        }
        if let Some(provider) = self.meter_provider
            && let Err(e) = provider.shutdown()
        {
            tracing::warn!("flushing metrics: {e}");
        }
    }
}

// ---------- metrics ----------

struct Metrics {
    http_request: Histogram<f64>,
    tool_call: Histogram<f64>,
    imap_connect: Histogram<f64>,
    smtp_send: Histogram<f64>,
}

/// Created on first use, after `init` has set the meter provider. Without
/// one, the global meter is a no-op.
static METRICS: LazyLock<Metrics> = LazyLock::new(|| {
    let meter = global::meter(SCOPE);
    let histogram = |name: &'static str, description: &'static str| {
        meter
            .f64_histogram(name)
            .with_unit("s")
            .with_description(description)
            .with_boundaries(DURATION_BUCKETS.to_vec())
            .build()
    };
    Metrics {
        http_request: histogram(
            "http.server.request.duration",
            "Duration of HTTP requests to the server",
        ),
        tool_call: histogram(
            "mcp.server.operation.duration",
            "Duration of MCP tool calls, from request to result",
        ),
        imap_connect: histogram(
            "seznam.imap.connect.duration",
            "Time to connect, start TLS and log in to the IMAP server",
        ),
        smtp_send: histogram(
            "seznam.smtp.send.duration",
            "Time to connect to the SMTP server and send one message",
        ),
    }
});

/// `error.type` for a failure with no finer category, as the semantic
/// conventions spell it.
const OTHER_ERROR: &str = "_OTHER";

fn with_error(mut attrs: Vec<KeyValue>, ok: bool) -> Vec<KeyValue> {
    if !ok {
        attrs.push(KeyValue::new("error.type", OTHER_ERROR));
    }
    attrs
}

pub fn record_imap_connect(host: &str, elapsed: Duration, ok: bool) {
    let attrs = with_error(vec![KeyValue::new("server.address", host.to_string())], ok);
    METRICS.imap_connect.record(elapsed.as_secs_f64(), &attrs);
}

pub fn record_smtp_send(host: &str, elapsed: Duration, ok: bool) {
    let attrs = with_error(vec![KeyValue::new("server.address", host.to_string())], ok);
    METRICS.smtp_send.record(elapsed.as_secs_f64(), &attrs);
}

// ---------- tool calls ----------

/// Span for one `tools/call`, under the HTTP request that carried it.
///
/// rmcp runs tool calls on the session's task, not the request's, so the
/// parent comes from the request extensions instead of the current span.
pub fn tool_span(tool: &str, request: Option<&RequestSpan>) -> Span {
    tracing::info_span!(
        target: SPANS,
        parent: request.and_then(|r| r.0.id()),
        "mcp.tool_call",
        otel.name = %format_args!("tools/call {tool}"),
        mcp.method.name = "tools/call",
        gen_ai.operation.name = "execute_tool",
        gen_ai.tool.name = %tool,
    )
}

/// How a tool call ended.
pub enum ToolOutcome<'a> {
    Ok,
    /// The tool ran and reported an error in its result.
    ToolError(&'a str),
    /// The call failed before the tool could run: unknown tool, bad
    /// arguments. Carries the JSON-RPC error code.
    Protocol(i32, &'a str),
}

pub fn finish_tool_call(span: &Span, tool: &str, elapsed: Duration, outcome: &ToolOutcome<'_>) {
    let mut attrs = vec![
        KeyValue::new("mcp.method.name", "tools/call"),
        KeyValue::new("gen_ai.tool.name", tool.to_string()),
    ];
    match outcome {
        ToolOutcome::Ok => {}
        ToolOutcome::ToolError(message) => {
            span.set_status(Status::error(message.to_string()));
            attrs.push(KeyValue::new("error.type", "tool_error"));
        }
        ToolOutcome::Protocol(code, message) => {
            span.set_status(Status::error(message.to_string()));
            attrs.push(KeyValue::new("error.type", code.to_string()));
            attrs.push(KeyValue::new("rpc.response.status_code", code.to_string()));
        }
    }
    METRICS.tool_call.record(elapsed.as_secs_f64(), &attrs);
}

// ---------- HTTP ----------

/// The HTTP request's span, stored in its extensions so a tool call can
/// find its parent.
#[derive(Clone, Debug)]
pub struct RequestSpan(pub Span);

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|v| v.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(axum::http::HeaderName::as_str).collect()
    }
}

/// The request method, or `_OTHER` for one outside the standard set, so a
/// client inventing methods can't add metric series.
fn known_method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::CONNECT => "CONNECT",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::PATCH => "PATCH",
        _ => "_OTHER",
    }
}

/// Middleware: a server span and a duration metric for each request. A
/// `traceparent` header from the client becomes the span's parent.
///
/// Both end when the response body does. MCP answers a POST with an SSE
/// stream, so the headers go out before the tool has even started.
pub async fn trace_http(mut request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = known_method(request.method());
    // The route template, never the raw path, so a scan for random URLs
    // can't blow up the metric's cardinality.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str)
        .to_string();
    // The conventions name a span with an unknown method just "HTTP".
    let name_method = if method == "_OTHER" { "HTTP" } else { method };
    let span = tracing::info_span!(
        target: SPANS,
        "http.request",
        otel.name = %format_args!("{name_method} {route}"),
        otel.kind = "server",
        http.request.method = method,
        http.route = %route,
        http.response.status_code = tracing::field::Empty,
    );
    let remote =
        global::get_text_map_propagator(|p| p.extract(&HeaderExtractor(request.headers())));
    let _ = span.set_parent(remote);
    request.extensions_mut().insert(RequestSpan(span.clone()));

    let response = next.run(request).instrument(span.clone()).await;

    let status = response.status();
    span.record("http.response.status_code", i64::from(status.as_u16()));
    // Server spans count only 5xx as errors.
    if status.is_server_error() {
        span.set_status(Status::error(""));
    }
    let mut attrs = vec![
        KeyValue::new("http.request.method", method),
        KeyValue::new("http.route", route),
        KeyValue::new("http.response.status_code", i64::from(status.as_u16())),
    ];
    if status.is_server_error() {
        attrs.push(KeyValue::new("error.type", status.as_str().to_string()));
    }
    let (parts, body) = response.into_parts();
    let body = TracedBody {
        inner: body,
        span,
        finish: Some((started, attrs)),
    };
    Response::from_parts(parts, Body::new(body))
}

/// A response body that keeps the request span open and records the
/// duration metric when the last frame goes out, the body fails, or the
/// client hangs up and the body is dropped.
struct TracedBody {
    inner: Body,
    span: Span,
    finish: Option<(Instant, Vec<KeyValue>)>,
}

impl TracedBody {
    fn finish(&mut self) {
        if let Some((started, attrs)) = self.finish.take() {
            // tracing-opentelemetry ends a span at its last exit, so enter
            // it once more here.
            let _entered = self.span.enter();
            METRICS
                .http_request
                .record(started.elapsed().as_secs_f64(), &attrs);
        }
    }
}

impl HttpBody for TracedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let polled = {
            let _entered = this.span.enter();
            Pin::new(&mut this.inner).poll_frame(cx)
        };
        if matches!(polled, Poll::Ready(None | Some(Err(_)))) {
            this.finish();
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for TracedBody {
    fn drop(&mut self) {
        self.finish();
    }
}

/// A count as a span attribute. tracing-opentelemetry exports unsigned
/// fields as strings, so counts and ports go in as `i64`.
pub fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}
