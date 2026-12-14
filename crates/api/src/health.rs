use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::Public;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    /// Version of the running binary.
    version: String,
    database: DatabaseStatus,
    /// `"ok"` when the database answered, `"error"` otherwise. Mirrors the
    /// HTTP status: 200 for `"ok"`, 503 for `"error"`.
    status: String,
    /// When this process created its state, UTC ISO 8601. An orchestrator
    /// reads a restart from the value changing.
    started_at: String,
    /// Seconds since `started_at`.
    uptime_seconds: u64,
    /// How long the database ping took, in milliseconds. `null` when the
    /// ping failed.
    database_latency_ms: Option<u64>,
    /// Scheduled-task rows by last status. `null` when the counts could not
    /// be read; the health status does not depend on them.
    tasks: Option<TaskCounts>,
    /// Whether the scheduler that runs the background tasks is attached.
    /// `200` does not depend on it: a state built without one (tests) is
    /// still healthy as an HTTP server.
    scheduler: String,
}

#[derive(Serialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskCounts {
    /// Registered task rows.
    registered: u64,
    /// Tasks whose last run is still going.
    running: u64,
    /// Tasks whose last run succeeded.
    ok: u64,
    /// Tasks whose last run failed.
    failed: u64,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum DatabaseStatus {
    Ok,
    Error,
}

/// Health check. Public.
#[utoipa::path(
    get,
    path = "/api/v1/health",
    tag = "system",
    responses(
        (status = 200, description = "The service works", body = Health),
        (status = 503, description = "The database does not answer", body = Health),
    )
)]
pub async fn health(_: Public, State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    let ping_started = std::time::Instant::now();
    let (status_code, database, database_latency_ms) = match state.db.ping().await {
        Ok(()) => (
            StatusCode::OK,
            DatabaseStatus::Ok,
            Some(u64::try_from(ping_started.elapsed().as_millis()).unwrap_or(u64::MAX)),
        ),
        Err(error) => {
            tracing::error!(%error, "database ping failed");
            (StatusCode::SERVICE_UNAVAILABLE, DatabaseStatus::Error, None)
        }
    };
    let tasks = if status_code.is_success() {
        match db::tasks::list(&state.db).await {
            Ok(rows) => {
                let mut counts = TaskCounts {
                    registered: u64::try_from(rows.len()).unwrap_or(u64::MAX),
                    ..Default::default()
                };
                for row in &rows {
                    match row.last_status.as_deref() {
                        Some("running") => counts.running += 1,
                        Some("ok") => counts.ok += 1,
                        Some("failed") => counts.failed += 1,
                        _ => {}
                    }
                }
                Some(counts)
            }
            Err(error) => {
                tracing::warn!(%error, "read scheduled task counts for health failed");
                None
            }
        }
    } else {
        None
    };
    let status = if matches!(database, DatabaseStatus::Ok) {
        "ok"
    } else {
        "error"
    }
    .to_owned();
    let version = env!("CARGO_PKG_VERSION").into();
    let health = Health {
        version,
        database,
        status,
        started_at: state.started_at.clone(),
        uptime_seconds: state.metrics.uptime().as_secs(),
        database_latency_ms,
        tasks,
        scheduler: if state.scheduler.is_some() {
            "running".to_owned()
        } else {
            "unavailable".to_owned()
        },
    };
    (status_code, Json(health))
}
