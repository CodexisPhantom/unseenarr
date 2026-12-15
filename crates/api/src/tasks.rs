//! Scheduled task status and run-now (docs/05-api.md, issue #67).

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SystemTasks};
use crate::error::Problem;
use crate::scheduler::TriggerError;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    name: String,
    interval_seconds: i64,
    last_run_at: Option<String>,
    last_status: Option<String>,
    last_error: Option<String>,
}

impl From<db::entities::scheduled_tasks::Model> for TaskStatus {
    fn from(row: db::entities::scheduled_tasks::Model) -> Self {
        Self {
            name: row.name,
            interval_seconds: i64::from(row.interval_seconds),
            last_run_at: row.last_run_at,
            last_status: row.last_status,
            last_error: row.last_error,
        }
    }
}

/// Every scheduled task and its last result.
#[utoipa::path(
    get,
    path = "/api/v1/tasks",
    operation_id = "list_tasks",
    tag = "system",
    responses(
        (status = 200, description = "The registered tasks", body = Vec<TaskStatus>),
        (status = 403, description = "Missing `system:tasks`", body = Problem),
    )
)]
pub async fn list(
    _: Require<SystemTasks>,
    State(state): State<AppState>,
) -> Result<Json<Vec<TaskStatus>>, Problem> {
    let rows = db::tasks::list(&state.db).await.map_err(|error| {
        tracing::error!(%error, "list scheduled tasks failed");
        Problem::internal()
    })?;
    Ok(Json(rows.into_iter().map(TaskStatus::from).collect()))
}

/// Starts a task now and returns without waiting for it.
#[utoipa::path(
    post,
    path = "/api/v1/tasks/{name}/run",
    tag = "system",
    params(("name" = String, Path, description = "Task name")),
    responses(
        (status = 202, description = "The task started", body = TaskStatus),
        (status = 403, description = "Missing `system:tasks`", body = Problem),
        (status = 404, description = "No such task", body = Problem),
        (status = 409, description = "The task is running already", body = Problem),
        (status = 503, description = "Server is shutting down", body = Problem),
    )
)]
pub async fn run(
    _: Require<SystemTasks>,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<(StatusCode, Json<TaskStatus>), Problem> {
    let scheduler = state.scheduler.as_ref().ok_or_else(Problem::internal)?;
    match scheduler.trigger(&name).await {
        Ok(()) => {}
        Err(TriggerError::Unknown) => return Err(Problem::not_found()),
        Err(TriggerError::Running) => {
            return Err(Problem::conflict(
                "task_running",
                "The task is running already.",
            ));
        }
        Err(TriggerError::Storage) => return Err(Problem::internal()),
        Err(TriggerError::ShuttingDown) => {
            return Err(Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "Server is shutting down.",
            ));
        }
    }
    let row = db::tasks::find(&state.db, &name)
        .await
        .map_err(|error| {
            tracing::error!(%error, %name, "read scheduled task failed");
            Problem::internal()
        })?
        .ok_or_else(Problem::not_found)?;
    Ok((StatusCode::ACCEPTED, Json(row.into())))
}
