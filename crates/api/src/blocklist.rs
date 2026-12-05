//! Release blocklist (`GET /api/v1/blocklist`, `DELETE /api/v1/blocklist/{id}`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::json;
use unseenarr_core::permission::Permission;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{QueueManage, Require, allowed_root_folders, ensure_root_folder_access};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "blocklist");
    Problem::internal()
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlocklistItem {
    pub id: i32,
    pub movie_id: i32,
    pub movie_title: String,
    pub movie_year: i32,
    pub release_title: String,
    pub indexer_id: Option<i32>,
    pub reason: String,
    pub created_at: String,
}

/// Blocklisted releases that will not be grabbed again, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/blocklist",
    tag = "queue",
    responses(
        (status = 200, description = "Blocklisted releases", body = Vec<BlocklistItem>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_blocklist(
    caller: Require<QueueManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<BlocklistItem>>, Problem> {
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueManage).await?;
    let rows = db::downloads::list_blocklist_with_movie(&state.db)
        .await
        .map_err(failed)?;
    let items = rows
        .into_iter()
        .filter(|row| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&row.movie.root_folder_id))
        })
        .map(|row| BlocklistItem {
            id: row.entry.id,
            movie_id: row.movie.id,
            movie_title: row.movie.title,
            movie_year: row.movie.year,
            release_title: row.entry.release_title,
            indexer_id: row.entry.indexer_id,
            reason: row.entry.reason,
            created_at: row.entry.created_at,
        })
        .collect();
    Ok(Json(items))
}

/// Removes one blocklist entry so its release can be grabbed again.
#[utoipa::path(
    delete,
    path = "/api/v1/blocklist/{id}",
    tag = "queue",
    params(
        ("id" = i32, Path, description = "Blocklist entry id"),
    ),
    responses(
        (status = 204, description = "Removed from the blocklist"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such blocklist entry", body = Problem),
    )
)]
pub async fn remove_blocklist_item(
    caller: Require<QueueManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let entry = db::downloads::find_blocklist(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let movie = db::movies::find(&state.db, entry.movie_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        movie.model.root_folder_id,
    )
    .await?;

    if !db::downloads::delete_blocklist(&state.db, id)
        .await
        .map_err(failed)?
    {
        return Err(Problem::not_found());
    }

    let event = Event::new("blocklist.removed")
        .target("blocklist", id)
        .data(json!({
            "movieId": entry.movie_id,
            "releaseTitle": entry.release_title,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    Ok(StatusCode::NO_CONTENT)
}
