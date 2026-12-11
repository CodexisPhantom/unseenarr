//! The import exclusion list (issue #355, docs/14-compatibility.md).
//!
//! Entries are created by deleting a movie or show with
//! `addImportExclusion=true` and removed here, which is the way back for a
//! title the caller later wants to add again: every add path refuses an
//! excluded title while its entry stands.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::entities::import_exclusions;
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{LibraryDelete, LibraryRead, Require};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportExclusion {
    id: i32,
    /// `movie` or `show`.
    kind: String,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    /// The title the movie or show had when it was excluded.
    title: String,
    created_at: String,
}

impl From<import_exclusions::Model> for ImportExclusion {
    fn from(model: import_exclusions::Model) -> Self {
        Self {
            id: model.id,
            kind: model.kind,
            tmdb_id: model.tmdb_id,
            tvdb_id: model.tvdb_id,
            title: model.title,
            created_at: model.created_at,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "import exclusions");
    Problem::internal()
}

/// Every exclusion, by kind then title.
#[utoipa::path(
    get,
    path = "/api/v1/import-exclusions",
    tag = "import-exclusions",
    responses(
        (status = 200, description = "The exclusion list", body = Vec<ImportExclusion>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_exclusions(
    _caller: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ImportExclusion>>, Problem> {
    let rows = db::import_exclusions::list(&state.db)
        .await
        .map_err(failed)?;
    Ok(Json(rows.into_iter().map(ImportExclusion::from).collect()))
}

/// Removes one exclusion, so the title can be added again.
#[utoipa::path(
    delete,
    path = "/api/v1/import-exclusions/{id}",
    tag = "import-exclusions",
    params(("id" = i32, Path, description = "Exclusion id")),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such exclusion", body = Problem),
    )
)]
pub async fn delete_exclusion(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let rows = db::import_exclusions::list(&state.db)
        .await
        .map_err(failed)?;
    let Some(row) = rows.into_iter().find(|row| row.id == id) else {
        return Err(Problem::not_found());
    };
    db::import_exclusions::delete(&state.db, id)
        .await
        .map_err(failed)?;
    let event = Event::new("import_exclusion.removed")
        .target("import_exclusion", id)
        .data(json!({
            "kind": row.kind,
            "tmdbId": row.tmdb_id,
            "tvdbId": row.tvdb_id,
            "title": row.title,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}
