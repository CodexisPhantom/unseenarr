//! Release blocklist (`GET /api/v1/blocklist`, `DELETE /api/v1/blocklist/{id}`).
//! A row targets one movie or one show; the other fields stay null.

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
    /// Set for a movie row, null for a show row.
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// Set for a show row, null for a movie row.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub show_year: Option<i32>,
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
    let rows = db::downloads::list_blocklist_with_target(&state.db)
        .await
        .map_err(failed)?;
    let items = rows
        .into_iter()
        .filter(|row| {
            let root_folder_id = row
                .movie
                .as_ref()
                .map(|movie| movie.root_folder_id)
                .or_else(|| row.show.as_ref().map(|show| show.root_folder_id));
            allowed
                .as_ref()
                .is_none_or(|allowed| root_folder_id.is_some_and(|id| allowed.contains(&id)))
        })
        .map(|row| BlocklistItem {
            id: row.entry.id,
            movie_id: row.movie.as_ref().map(|movie| movie.id),
            movie_title: row.movie.as_ref().map(|movie| movie.title.clone()),
            movie_year: row.movie.as_ref().map(|movie| movie.year),
            show_id: row.show.as_ref().map(|show| show.id),
            show_title: row.show.as_ref().map(|show| show.title.clone()),
            show_year: row.show.as_ref().map(|show| show.year),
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
    let root_folder_id = match (entry.movie_id, entry.show_id) {
        (Some(movie_id), _) => {
            db::movies::find(&state.db, movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?
                .model
                .root_folder_id
        }
        (None, Some(show_id)) => {
            db::shows::find(&state.db, show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?
                .root_folder_id
        }
        (None, None) => return Err(Problem::not_found()),
    };
    ensure_root_folder_access(&state, &caller, Permission::QueueManage, root_folder_id).await?;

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
            "showId": entry.show_id,
            "releaseTitle": entry.release_title,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    Ok(StatusCode::NO_CONTENT)
}
