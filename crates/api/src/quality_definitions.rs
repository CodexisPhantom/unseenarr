//! Size limits per quality (docs/07-release-scoring.md, "Quality definitions
//! (size limits)").

use axum::Json;
use axum::extract::{Path, Query, State};
use db::entities::quality_definitions;
use db::quality_definitions::Values;
use serde::{Deserialize, Deserializer, Serialize};
use unseenarr_core::quality::{Quality, SizeLimits};
use utoipa::IntoParams;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{ProfilesManage, ProfilesRead, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QualityDefinition {
    /// `movie` or `show`: which media kind the size limits belong to.
    media_kind: String,
    /// Radarr's id of the quality.
    quality_id: i32,
    /// Radarr's name of the quality, for example `Bluray-1080p`.
    name: String,
    /// The name shown to users. Starts equal to `name`.
    title: String,
    /// Megabytes per minute of runtime.
    min_size: f64,
    /// Megabytes per minute. Absent: no preference.
    preferred_size: Option<f64>,
    /// Megabytes per minute. Absent: no limit.
    max_size: Option<f64>,
}

/// A field that is absent keeps the stored value; `null` clears the two
/// optional sizes.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QualityDefinitionPatch {
    title: Option<String>,
    min_size: Option<f64>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<f64>, nullable = true)]
    preferred_size: Option<Option<f64>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<f64>, nullable = true)]
    max_size: Option<Option<f64>>,
}

/// Tells an absent field (`None`) from a `null` one (`Some(None)`).
fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(deserializer).map(Some)
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "quality definitions");
    Problem::internal()
}

fn response(model: quality_definitions::Model) -> Option<QualityDefinition> {
    let quality = Quality::from_id(model.quality_id)?;
    Some(QualityDefinition {
        media_kind: model.media_kind,
        quality_id: model.quality_id,
        name: quality.name().to_owned(),
        title: model.title,
        min_size: model.min_size,
        preferred_size: model.preferred_size,
        max_size: model.max_size,
    })
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    /// `movie` (the default) or `show`.
    media_kind: Option<String>,
}

fn checked_kind(kind: Option<String>) -> Result<String, Problem> {
    match kind.as_deref() {
        None | Some(db::quality_definitions::MOVIE) => {
            Ok(db::quality_definitions::MOVIE.to_owned())
        }
        Some(db::quality_definitions::SHOW) => Ok(db::quality_definitions::SHOW.to_owned()),
        Some(_) => Err(Problem::validation(
            "mediaKind",
            "must be `movie` or `show`",
        )),
    }
}

/// Every quality with its size limits, lowest quality first.
#[utoipa::path(
    get,
    path = "/api/v1/quality-definitions",
    tag = "quality-definitions",
    responses(
        (status = 200, description = "The definitions, in the default quality order", body = Vec<QualityDefinition>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    ),
    params(ListParams),
)]
pub async fn list_definitions(
    _: Require<ProfilesRead>,
    State(state): State<AppState>,
    Query(params): Query<ListParams>,
) -> Result<Json<Vec<QualityDefinition>>, Problem> {
    let kind = checked_kind(params.media_kind)?;
    let mut rows = db::quality_definitions::list_for_kind(&state.db, &kind)
        .await
        .map_err(failed)?;
    let position = |id: i32| Quality::ALL.iter().position(|quality| quality.id() == id);
    rows.sort_by_key(|row| position(row.quality_id));
    Ok(Json(rows.into_iter().filter_map(response).collect()))
}

/// Changes the limits of one quality.
#[utoipa::path(
    patch,
    path = "/api/v1/quality-definitions/{qualityId}",
    tag = "quality-definitions",
    params(("qualityId" = i32, Path, description = "Radarr's id of the quality")),
    request_body = QualityDefinitionPatch,
    responses(
        (status = 200, description = "The changed definition", body = QualityDefinition),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such quality", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_definition(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(quality_id): Path<i32>,
    Json(body): Json<QualityDefinitionPatch>,
) -> Result<Json<QualityDefinition>, Problem> {
    update_for_kind(
        caller,
        state,
        ip,
        db::quality_definitions::MOVIE.to_owned(),
        quality_id,
        body,
    )
    .await
}

/// Changes the limits of one quality of one media kind.
#[utoipa::path(
    patch,
    path = "/api/v1/quality-definitions/{mediaKind}/{qualityId}",
    tag = "quality-definitions",
    params(
        ("mediaKind" = String, Path, description = "`movie` or `show`"),
        ("qualityId" = i32, Path, description = "Radarr's id of the quality")
    ),
    request_body = QualityDefinitionPatch,
    responses(
        (status = 200, description = "The changed definition", body = QualityDefinition),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such quality", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_definition_for_kind(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((media_kind, quality_id)): Path<(String, i32)>,
    Json(body): Json<QualityDefinitionPatch>,
) -> Result<Json<QualityDefinition>, Problem> {
    let kind = checked_kind(Some(media_kind))?;
    update_for_kind(caller, state, ip, kind, quality_id, body).await
}

async fn update_for_kind(
    caller: Require<ProfilesManage>,
    state: AppState,
    ip: ClientIp,
    media_kind: String,
    quality_id: i32,
    body: QualityDefinitionPatch,
) -> Result<Json<QualityDefinition>, Problem> {
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<(QualityDefinition, QualityDefinition), Problem> = async {
        let current = db::quality_definitions::find_for_kind(&txn, &media_kind, quality_id)
            .await
            .map_err(failed)?
            .and_then(response)
            .ok_or_else(Problem::not_found)?;
        let title = match body.title {
            Some(title) if title.trim().is_empty() => {
                return Err(Problem::validation("title", "must not be empty"));
            }
            Some(title) => title.trim().to_owned(),
            None => current.title.clone(),
        };
        let values = Values {
            title,
            min_size: body.min_size.unwrap_or(current.min_size),
            preferred_size: body.preferred_size.unwrap_or(current.preferred_size),
            max_size: body.max_size.unwrap_or(current.max_size),
        };
        let limits = SizeLimits {
            min: values.min_size,
            preferred: values.preferred_size,
            max: values.max_size,
        };
        if let Err(error) = limits.validate() {
            return Err(Problem::validation(error.field, error.message));
        }

        let updated =
            db::quality_definitions::update_for_kind(&txn, &media_kind, quality_id, values)
                .await
                .map_err(failed)?
                .and_then(response)
                .ok_or_else(Problem::not_found)?;
        Ok((current, updated))
    }
    .await;
    let (current, updated) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback quality definition update");
            }
            return Err(problem);
        }
    };
    let changes = Changes::new()
        .field("title", &current.title, &updated.title)
        .field("minSize", current.min_size, updated.min_size)
        .field(
            "preferredSize",
            current.preferred_size,
            updated.preferred_size,
        )
        .field("maxSize", current.max_size, updated.max_size);
    let event = Event::new("quality_definition.updated")
        .target("quality_definition", quality_id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(updated))
}
