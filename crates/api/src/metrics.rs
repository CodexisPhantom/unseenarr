//! Request tracing and the Prometheus metrics surface (issue #382,
//! docs/13-deployment.md "Metrics").
//!
//! The registry is in-process and resets on restart: a homelab operator
//! scrapes it with Prometheus instead of parsing logs. Labels are bounded
//! on purpose — method and status for HTTP requests, task name and outcome
//! for scheduled tasks, download state for queue depth — so no id or path
//! can blow up the series count. An actual SSE response (`text/event-stream`)
//! is excluded from the request counter and histogram: its connection
//! lifetime is not request latency. Failed requests to the events path are
//! still counted and logged like any other response.
//!
//! Every request also gets a correlation id: an inbound `x-request-id` is
//! reused when it is 1 to 128 characters from `A-Z`, `a-z`, `0-9`, `-`, `_`,
//! `.` or `:`, otherwise one is generated. The id goes on the response and on
//! the completion log line (except the SSE stream, which is not logged per
//! request), so a client error report can be matched to the server logs (and
//! to any proxy or tracing tool upstream that forwards the header). Spans are
//! not exported anywhere (no OpenTelemetry collector): structured logs plus
//! this id are the tracing surface, deliberately.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tracing::Instrument;

use crate::AppState;
use crate::access::{Require, SystemMetrics};
use crate::error::Problem;

/// Latency histogram bucket bounds, in seconds.
const BUCKETS_SECONDS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Header carrying the per-request correlation id.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// One histogram: per-bucket counts (each observation lands in the first
/// bucket that covers it), the sum and the total count.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Histogram {
    buckets: [u64; BUCKETS_SECONDS.len()],
    sum_seconds: f64,
    count: u64,
}

impl Histogram {
    fn record(&mut self, duration: Duration) {
        let seconds = duration.as_secs_f64();
        self.sum_seconds += seconds;
        self.count += 1;
        for (index, bound) in BUCKETS_SECONDS.iter().enumerate() {
            if seconds <= *bound {
                self.buckets[index] += 1;
                return;
            }
        }
    }
}

/// A point-in-time copy of the registry, rendered by the metrics endpoint.
#[derive(Debug, Default)]
struct Snapshot {
    requests: BTreeMap<(String, String), u64>,
    http_duration: Histogram,
    in_flight: i64,
    tasks: BTreeMap<(String, String), u64>,
    task_duration: Histogram,
    uptime_seconds: u64,
}

struct Inner {
    started: Instant,
    requests: Mutex<BTreeMap<(String, String), u64>>,
    http_duration: Mutex<Histogram>,
    in_flight: AtomicI64,
    tasks: Mutex<BTreeMap<(String, String), u64>>,
    task_duration: Mutex<Histogram>,
    sequence: AtomicU64,
}

struct InFlightGuard(Metrics);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.inner.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The in-process metrics registry held by [`AppState`].
#[derive(Clone)]
pub struct Metrics {
    inner: Arc<Inner>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Normalizes an HTTP method to a bounded label set.
fn method_label(method: &str) -> String {
    match method {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => method.to_owned(),
        _ => "OTHER".to_owned(),
    }
}

impl Metrics {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                started: Instant::now(),
                requests: Mutex::new(BTreeMap::new()),
                http_duration: Mutex::new(Histogram::default()),
                in_flight: AtomicI64::new(0),
                tasks: Mutex::new(BTreeMap::new()),
                task_duration: Mutex::new(Histogram::default()),
                sequence: AtomicU64::new(0),
            }),
        }
    }

    /// Seconds since the registry was created (process start, in practice).
    #[must_use]
    pub fn uptime(&self) -> Duration {
        self.inner.started.elapsed()
    }

    /// The correlation id for one request: the inbound `x-request-id` when
    /// it is usable, otherwise a generated unique one.
    fn request_id(&self, inbound: Option<&str>) -> String {
        if let Some(id) = inbound.filter(|id| valid_request_id(id)) {
            return id.to_owned();
        }
        let sequence = self.inner.sequence.fetch_add(1, Ordering::Relaxed);
        let nanos = self.inner.started.elapsed().as_nanos();
        format!("{sequence:08x}{nanos:024x}")
    }

    fn track_request(&self) -> InFlightGuard {
        self.inner.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard(self.clone())
    }

    /// Counts one finished HTTP request and folds its duration into the
    /// histogram.
    pub fn record_request(&self, method: &str, status: u16, duration: Duration) {
        let key = (method_label(method), status.to_string());
        *locked(&self.inner.requests).entry(key).or_default() += 1;
        locked(&self.inner.http_duration).record(duration);
    }

    /// Counts one scheduled task run (`"ok"` or `"failed"`) and folds its
    /// duration into the task histogram.
    pub fn record_task(&self, task: &str, outcome: &str, duration: Duration) {
        let outcome = if outcome == "ok" { "ok" } else { "failed" };
        let key = (task.to_owned(), outcome.to_owned());
        *locked(&self.inner.tasks).entry(key).or_default() += 1;
        locked(&self.inner.task_duration).record(duration);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            requests: locked(&self.inner.requests).clone(),
            http_duration: *locked(&self.inner.http_duration),
            in_flight: self.inner.in_flight.load(Ordering::Relaxed),
            tasks: locked(&self.inner.tasks).clone(),
            task_duration: *locked(&self.inner.task_duration),
            uptime_seconds: self.uptime().as_secs(),
        }
    }
}

/// An inbound correlation id is reused only when it is short ASCII with no
/// separators that could forge log lines or headers.
fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Whether `response` is the SSE stream, excluded from the request metrics.
/// The response content type decides, not only the path: a failed request to
/// `/api/v1/events` (a 401, for example) is still a normal request.
fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| {
            content_type.split(';').next().is_some_and(|media_type| {
                media_type.trim().eq_ignore_ascii_case("text/event-stream")
            })
        })
}

fn request_path(req: &Request) -> String {
    req.uri().path().to_owned()
}

/// Tracing middleware: assigns the correlation id, spans the request,
/// logs its completion, records the metrics, and stamps the response.
pub async fn trace_requests(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let inbound = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let request_id = state.metrics.request_id(inbound.as_deref());
    let method = req.method().as_str().to_owned();
    let path = request_path(&req);

    let in_flight = state.metrics.track_request();
    let started = Instant::now();
    let span = tracing::info_span!(
        "http.request",
        request_id = %request_id,
        method = %method,
    );
    let mut response = next.run(req).instrument(span).await;
    let duration = started.elapsed();
    drop(in_flight);

    let status = response.status();
    if !is_event_stream(&response) {
        state
            .metrics
            .record_request(&method, status.as_u16(), duration);
        let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        // The health probe runs often: keep it at debug so it does not drown
        // the log. The path is logged, the query string is not: it can carry
        // an API key (`?apikey=`) that must never reach the logs. A client
        // error (4xx) stays at info so it never looks like a server fault;
        // the compat auth tests also require a 401 to emit no warning.
        let is_health = path == "/api/v1/health" || path.ends_with("/api/v1/health");
        if is_health {
            tracing::debug!(request_id = %request_id, %method, %path, status = status.as_u16(), duration_ms, "http request");
        } else if status.is_server_error() {
            tracing::error!(request_id = %request_id, %method, %path, status = status.as_u16(), duration_ms, "http request");
        } else {
            tracing::info!(request_id = %request_id, %method, %path, status = status.as_u16(), duration_ms, "http request");
        }
    }
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

/// Escapes a value for a Prometheus label, per the exposition format.
fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn write_histogram(out: &mut String, name: &str, histogram: &Histogram) {
    let mut cumulative = 0u64;
    for (index, bound) in BUCKETS_SECONDS.iter().enumerate() {
        cumulative += histogram.buckets[index];
        out.push_str(&format!("{name}_bucket{{le=\"{bound}\"}} {cumulative}\n"));
    }
    out.push_str(&format!(
        "{name}_bucket{{le=\"+Inf\"}} {}\n",
        histogram.count
    ));
    out.push_str(&format!("{name}_sum {:.6}\n", histogram.sum_seconds));
    out.push_str(&format!("{name}_count {}\n", histogram.count));
}

/// Renders the registry in Prometheus text exposition format.
fn render(
    snapshot: &Snapshot,
    queue_depth: Option<&BTreeMap<String, u64>>,
    indexer_requests: Option<&BTreeMap<(String, String), u64>>,
    imported_grabs: Option<u64>,
    database_up: bool,
) -> String {
    let mut out = String::new();
    out.push_str("# HELP unseenarr_build_info Build information.\n");
    out.push_str("# TYPE unseenarr_build_info gauge\n");
    out.push_str(&format!(
        "unseenarr_build_info{{version=\"{}\"}} 1\n",
        escape_label(env!("CARGO_PKG_VERSION"))
    ));

    out.push_str(
        "# HELP unseenarr_database_up Whether the database answered a ping (1) or not (0).\n",
    );
    out.push_str("# TYPE unseenarr_database_up gauge\n");
    out.push_str(&format!(
        "unseenarr_database_up {}\n",
        u8::from(database_up)
    ));

    out.push_str("# HELP unseenarr_uptime_seconds Seconds since the process started.\n");
    out.push_str("# TYPE unseenarr_uptime_seconds gauge\n");
    out.push_str(&format!(
        "unseenarr_uptime_seconds {}\n",
        snapshot.uptime_seconds
    ));

    out.push_str("# HELP unseenarr_http_requests_in_flight Requests currently being served.\n");
    out.push_str("# TYPE unseenarr_http_requests_in_flight gauge\n");
    out.push_str(&format!(
        "unseenarr_http_requests_in_flight {}\n",
        snapshot.in_flight
    ));

    out.push_str("# HELP unseenarr_http_requests_total HTTP requests served, by method and status. The SSE stream is excluded.\n");
    out.push_str("# TYPE unseenarr_http_requests_total counter\n");
    for ((method, status), count) in &snapshot.requests {
        out.push_str(&format!(
            "unseenarr_http_requests_total{{method=\"{}\",status=\"{}\"}} {count}\n",
            escape_label(method),
            escape_label(status)
        ));
    }

    out.push_str("# HELP unseenarr_http_request_duration_seconds HTTP request latency. The SSE stream is excluded.\n");
    out.push_str("# TYPE unseenarr_http_request_duration_seconds histogram\n");
    write_histogram(
        &mut out,
        "unseenarr_http_request_duration_seconds",
        &snapshot.http_duration,
    );

    out.push_str("# HELP unseenarr_task_runs_total Scheduled task runs, by task and outcome.\n");
    out.push_str("# TYPE unseenarr_task_runs_total counter\n");
    for ((task, outcome), count) in &snapshot.tasks {
        out.push_str(&format!(
            "unseenarr_task_runs_total{{task=\"{}\",outcome=\"{}\"}} {count}\n",
            escape_label(task),
            escape_label(outcome)
        ));
    }

    out.push_str("# HELP unseenarr_task_run_duration_seconds Scheduled task run duration.\n");
    out.push_str("# TYPE unseenarr_task_run_duration_seconds histogram\n");
    write_histogram(
        &mut out,
        "unseenarr_task_run_duration_seconds",
        &snapshot.task_duration,
    );

    out.push_str("# HELP unseenarr_queue_depth Downloads still in progress; terminal states (imported, failed, removed) are excluded.\n");
    out.push_str("# TYPE unseenarr_queue_depth gauge\n");
    out.push_str(
        "# HELP unseenarr_downloads_by_state Download rows per state, terminal states included.\n",
    );
    out.push_str("# TYPE unseenarr_downloads_by_state gauge\n");
    if let Some(queue_depth) = queue_depth {
        let in_progress: u64 = queue_depth
            .iter()
            .filter(|(state_name, _)| !db::downloads::is_final_state(state_name))
            .map(|(_, count)| count)
            .sum();
        out.push_str(&format!("unseenarr_queue_depth {in_progress}\n"));

        for (state_name, count) in queue_depth {
            out.push_str(&format!(
                "unseenarr_downloads_by_state{{state=\"{}\"}} {count}\n",
                escape_label(state_name)
            ));
        }
    }

    out.push_str("# HELP unseenarr_indexer_requests_total Indexer history rows, by request kind and outcome. Values come from retained history rows, so pruning lowers this gauge.\n");
    out.push_str("# TYPE unseenarr_indexer_requests_total gauge\n");
    if let Some(indexer_requests) = indexer_requests {
        for ((kind, outcome), count) in indexer_requests {
            out.push_str(&format!(
                "unseenarr_indexer_requests_total{{kind=\"{}\",outcome=\"{}\"}} {count}\n",
                escape_label(kind),
                escape_label(outcome)
            ));
        }
    }

    out.push_str("# HELP unseenarr_indexer_grabs_imported_total Grabs that ended in an import, across indexers. Values come from retained downloads rows, so pruning lowers this gauge.\n");
    out.push_str("# TYPE unseenarr_indexer_grabs_imported_total gauge\n");
    if let Some(imported_grabs) = imported_grabs {
        out.push_str(&format!(
            "unseenarr_indexer_grabs_imported_total {imported_grabs}\n"
        ));
    }
    out
}

async fn collect_metrics(state: &AppState) -> String {
    let database_up = state.db.ping().await.is_ok();
    let queue_depth = if database_up {
        match db::downloads::state_counts(&state.db).await {
            Ok(counts) => Some(counts),
            Err(error) => {
                tracing::error!(%error, "read download queue depth for metrics");
                None
            }
        }
    } else {
        None
    };
    let (indexer_requests, imported_grabs) = if database_up {
        let requests = match db::indexer_history::request_counts(&state.db).await {
            Ok(counts) => Some(counts),
            Err(error) => {
                tracing::error!(%error, "read indexer request counts for metrics");
                None
            }
        };
        let imports = match db::indexer_history::imported_grabs(&state.db).await {
            Ok(count) => Some(count),
            Err(error) => {
                tracing::error!(%error, "read imported indexer grabs for metrics");
                None
            }
        };
        (requests, imports)
    } else {
        (None, None)
    };
    render(
        &state.metrics.snapshot(),
        queue_depth.as_ref(),
        indexer_requests.as_ref(),
        imported_grabs,
        database_up,
    )
}

/// Scrapes the metrics surface: request and task counters and histograms
/// from memory, queue depth and the database ping read live.
#[utoipa::path(
    get,
    path = "/api/v1/metrics",
    operation_id = "get_metrics",
    tag = "system",
    responses(
        (status = 200, description = "Prometheus text exposition of the in-process metrics", content_type = "text/plain; version=0.0.4; charset=utf-8", body = String),
        (status = 403, description = "Missing `system:metrics`", body = Problem),
    )
)]
pub async fn endpoint(_: Require<SystemMetrics>, State(state): State<AppState>) -> Response {
    let body = collect_metrics(&state).await;
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_buckets_are_cumulative() {
        let mut histogram = Histogram::default();
        histogram.record(Duration::from_millis(3));
        histogram.record(Duration::from_millis(40));
        histogram.record(Duration::from_secs(30));
        assert_eq!(histogram.count, 3);
        // 3ms lands in le=0.005, 40ms in le=0.05, 30s only in +Inf.
        let mut out = String::new();
        write_histogram(&mut out, "test_seconds", &histogram);
        assert!(
            out.contains("test_seconds_bucket{le=\"0.005\"} 1\n"),
            "{out}"
        );
        assert!(
            out.contains("test_seconds_bucket{le=\"0.025\"} 1\n"),
            "{out}"
        );
        assert!(
            out.contains("test_seconds_bucket{le=\"0.05\"} 2\n"),
            "{out}"
        );
        assert!(
            out.contains("test_seconds_bucket{le=\"+Inf\"} 3\n"),
            "{out}"
        );
        assert!(out.contains("test_seconds_count 3\n"), "{out}");
        assert!(out.contains("test_seconds_sum 30.043000\n"), "{out}");
    }

    #[tokio::test]
    async fn unavailable_database_still_produces_metrics_without_queue_samples() {
        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "metrics-user").await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        state
            .metrics
            .record_request("GET", 200, Duration::from_millis(1));
        state.db.clone().close().await.unwrap();

        let text = collect_metrics(&state).await;

        assert!(text.lines().any(|line| line == "unseenarr_database_up 0"));
        assert!(text.lines().any(|line| {
            line == "unseenarr_http_requests_total{method=\"GET\",status=\"200\"} 1"
        }));
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_queue_depth "))
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_downloads_by_state{"))
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_indexer_requests_total{"))
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_indexer_grabs_imported_total "))
        );
    }

    #[test]
    fn dropped_in_flight_guard_releases_request_count() {
        let metrics = Metrics::new();
        let guard = metrics.track_request();
        assert_eq!(metrics.snapshot().in_flight, 1);

        drop(guard);

        assert_eq!(metrics.snapshot().in_flight, 0);
    }

    #[test]
    fn request_labels_are_bounded() {
        assert_eq!(method_label("GET"), "GET");
        assert_eq!(method_label("DELETE"), "DELETE");
        assert_eq!(method_label("BREW"), "OTHER");
        assert_eq!(method_label(""), "OTHER");
    }

    #[test]
    fn recorded_requests_and_tasks_render_with_escaped_labels() {
        let metrics = Metrics::new();
        metrics.record_request("GET", 200, Duration::from_millis(1));
        metrics.record_request("BREW", 418, Duration::from_millis(2));
        metrics.record_task("downloads.poll", "ok", Duration::from_millis(5));
        metrics.record_task("downloads.poll", "failed", Duration::from_millis(5));
        // An outcome outside the known pair counts as a failure.
        metrics.record_task("odd\"task", "panicked", Duration::from_millis(5));

        let mut queue = BTreeMap::new();
        queue.insert("queued".to_owned(), 2);
        queue.insert("importing".to_owned(), 1);
        // Terminal rows are reported per state but do not count as depth.
        queue.insert("imported".to_owned(), 5);
        let mut indexer_requests = BTreeMap::new();
        indexer_requests.insert(("search".to_owned(), "ok".to_owned()), 3);
        indexer_requests.insert(("grab".to_owned(), "failed".to_owned()), 1);
        let text = render(
            &metrics.snapshot(),
            Some(&queue),
            Some(&indexer_requests),
            Some(2),
            true,
        );
        assert!(
            text.contains("unseenarr_http_requests_total{method=\"GET\",status=\"200\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_http_requests_total{method=\"OTHER\",status=\"418\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_task_runs_total{task=\"downloads.poll\",outcome=\"ok\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "unseenarr_task_runs_total{task=\"downloads.poll\",outcome=\"failed\"} 1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_task_runs_total{task=\"odd\\\"task\",outcome=\"failed\"} 1\n"),
            "{text}"
        );
        assert!(text.contains("unseenarr_queue_depth 3\n"), "{text}");
        assert!(
            text.contains("unseenarr_downloads_by_state{state=\"queued\"} 2\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_downloads_by_state{state=\"imported\"} 5\n"),
            "{text}"
        );
        assert!(text.contains("unseenarr_database_up 1\n"), "{text}");
        assert!(
            text.contains("unseenarr_http_request_duration_seconds_count 2\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_task_run_duration_seconds_count 3\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_indexer_requests_total{kind=\"search\",outcome=\"ok\"} 3\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_indexer_requests_total{kind=\"grab\",outcome=\"failed\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains("unseenarr_indexer_grabs_imported_total 2\n"),
            "{text}"
        );
    }

    #[test]
    fn inbound_request_ids_are_validated() {
        assert!(valid_request_id("abc-123_X.y:z"));
        assert!(valid_request_id(&"a".repeat(128)));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id(&"a".repeat(129)));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id("line\nbreak"));
        assert!(!valid_request_id("quote\"id"));
        assert!(!valid_request_id("slash/id"));
        assert!(!valid_request_id("snowman-\u{2603}"));
    }

    #[test]
    fn generated_request_ids_are_unique_and_usable() {
        let metrics = Metrics::new();
        let first = metrics.request_id(None);
        let second = metrics.request_id(Some("bad id with spaces"));
        assert_ne!(first, second);
        assert!(valid_request_id(&first), "{first}");
        assert!(valid_request_id(&second), "{second}");
        assert_eq!(metrics.request_id(Some("kept-id")), "kept-id");
    }

    #[test]
    fn request_log_path_excludes_query_secrets_and_keeps_encoded_controls_safe() {
        let request = Request::builder()
            .uri("/api/v1/metrics?apikey=do-not-log&note=%0Aforged")
            .body(axum::body::Body::empty())
            .unwrap();

        assert_eq!(request_path(&request), "/api/v1/metrics");
    }

    #[test]
    fn event_stream_detection_uses_the_response_content_type() {
        let stream = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(is_event_stream(&stream));

        let stream_with_charset = Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(is_event_stream(&stream_with_charset));

        let unauthorized = Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/problem+json")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(!is_event_stream(&unauthorized));

        let json = Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(!is_event_stream(&json));
    }

    #[test]
    fn queue_samples_are_omitted_when_counts_are_unavailable() {
        let metrics = Metrics::new();
        let text = render(&metrics.snapshot(), None, None, None, true);
        assert!(text.contains("unseenarr_database_up 1\n"), "{text}");
        assert!(
            text.contains("# TYPE unseenarr_queue_depth gauge"),
            "{text}"
        );
        assert!(
            text.contains("# TYPE unseenarr_downloads_by_state gauge"),
            "{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_queue_depth ")),
            "{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("unseenarr_downloads_by_state{")),
            "{text}"
        );
    }

    #[test]
    fn label_escaping_covers_quotes_backslashes_and_newlines() {
        assert_eq!(escape_label("plain"), "plain");
        assert_eq!(escape_label("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
