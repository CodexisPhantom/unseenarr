//! Activity history (`GET /api/v1/history`, docs/05-api.md). One page of
//! grabbed, imported, failed, blocklisted and deleted events, newest first.

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unseenarr_core::permission::Permission;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{QueueRead, Require, allowed_root_folders};
use crate::error::Problem;

const DEFAULT_PAGE_SIZE: u64 = 50;
const MAX_PAGE_SIZE: u64 = 500;

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "history");
    Problem::internal()
}

/// Query of `GET /api/v1/history`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct HistoryParams {
    /// Only rows of this movie.
    movie_id: Option<i32>,
    /// Only rows of this show.
    show_id: Option<i32>,
    /// Only rows of this episode.
    episode_id: Option<i32>,
    /// For example `grabbed`, `imported`, `failed`, `blocklisted`, `deleted`.
    event: Option<String>,
    /// Starts at 1.
    page: Option<u64>,
    /// 1 to 500. Default 50.
    page_size: Option<u64>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub id: i32,
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// Set for a show event.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub show_year: Option<i32>,
    /// Set for an episode event: the episode the row names.
    pub episode_id: Option<i32>,
    /// `grabbed`, `imported`, `failed`, `blocklisted` or `deleted`.
    pub event: String,
    /// The event payload as written (release title, import path, message).
    #[schema(value_type = Object)]
    pub data: Value,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub page: u64,
    pub page_size: u64,
    pub total: u64,
}

/// The activity history, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/history",
    operation_id = "list_history",
    tag = "queue",
    params(HistoryParams),
    responses(
        (status = 200, description = "One page of history rows", body = HistoryPage),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_history(
    caller: Require<QueueRead>,
    State(state): State<AppState>,
    Query(params): Query<HistoryParams>,
) -> Result<Json<HistoryPage>, Problem> {
    let page = params.page.unwrap_or(1);
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if page == 0 {
        return Err(Problem::validation("page", "starts at 1"));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(Problem::validation("pageSize", "must be 1 to 500"));
    }
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueRead).await?;
    let filter = db::history::Filter {
        movie_id: params.movie_id,
        show_id: params.show_id,
        episode_id: params.episode_id,
        event: params.event,
        ..Default::default()
    };
    let (rows, total) =
        db::history::list_page(&state.db, &filter, allowed.as_ref(), page, page_size)
            .await
            .map_err(failed)?;
    let items = rows
        .into_iter()
        .map(|row| HistoryItem {
            id: row.entry.id,
            movie_id: row.entry.movie_id,
            movie_title: row.movie_title,
            movie_year: row.movie_year,
            show_id: row.show_id,
            show_title: row.show_title,
            show_year: row.show_year,
            episode_id: row.episode_id,
            event: row.entry.event,
            data: serde_json::from_str(&row.entry.data)
                .unwrap_or_else(|_| Value::String(row.entry.data.clone())),
            created_at: row.entry.created_at,
        })
        .collect();
    Ok(Json(HistoryPage {
        items,
        page,
        page_size,
        total,
    }))
}
