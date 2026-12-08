//! Radarr v3 `/customformat` compatibility routes used by Recyclarr
//! (docs/14-compatibility.md, section D).

use arr_compat::radarr::dto::CustomFormatResource;
use arr_compat::radarr::map::{self, CustomFormatView};
use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use db::custom_formats::{CustomFormatError, Values};
use db::entities::custom_formats;
use serde_json::json;
use unseenarr_core::permission::Permission;

use crate::AppState;
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatRouter, ValidationFailure};
use crate::custom_formats::{CustomFormatSpecification, validate_and_prepare};
use crate::error::Problem;

#[must_use]
pub fn routes() -> CompatRouter {
    CompatRouter::with_base(crate::radarr::API_BASE)
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/customformat",
            list_custom_formats,
        )
        .require(
            Permission::ProfilesManage,
            Method::POST,
            "/customformat",
            create_custom_format,
        )
        .require(
            Permission::ProfilesManage,
            Method::PUT,
            "/customformat/{id}",
            update_custom_format,
        )
        .require(
            Permission::ProfilesManage,
            Method::DELETE,
            "/customformat/{id}",
            delete_custom_format,
        )
}

fn failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "radarr compat custom formats");
    CompatError::internal()
}

fn format_error(error: CustomFormatError, attempted_name: &str) -> CompatError {
    match error {
        CustomFormatError::NotFound => CompatError::not_found(),
        CustomFormatError::NameTaken => CompatError::validation_errors(vec![
            ValidationFailure::new("name", "A custom format with this name already exists")
                .attempted_value(attempted_name)
                .error_code("CustomFormatExistsValidator"),
        ]),
        CustomFormatError::Db(error) => failed(error),
    }
}

fn problem_error(problem: Problem) -> CompatError {
    if let Some(first) = problem.errors.into_iter().next() {
        CompatError::validation(first.field, first.message)
    } else if problem.status == 409 {
        CompatError::bad_request(problem.title)
    } else if problem.status == 404 {
        CompatError::not_found()
    } else {
        CompatError::internal()
    }
}

fn specifications_of(
    body: &CustomFormatResource,
) -> Result<Vec<CustomFormatSpecification>, CompatError> {
    let value = serde_json::to_value(&body.specifications).map_err(failed)?;
    serde_json::from_value(value)
        .map_err(|error| CompatError::validation("specifications", error.to_string()))
}

fn resource(model: &custom_formats::Model) -> CustomFormatResource {
    map::custom_format(&CustomFormatView {
        id: model.id,
        name: model.name.clone(),
        include_custom_format_when_renaming: model.include_when_renaming,
        specifications: model.specifications.clone(),
    })
}

fn prepare(
    body: CustomFormatResource,
    trash_id: Option<String>,
    trash_synced: bool,
) -> Result<Values, CompatError> {
    let specifications = specifications_of(&body)?;
    validate_and_prepare(
        body.name,
        body.include_custom_format_when_renaming.unwrap_or(false),
        specifications,
        trash_id,
        trash_synced,
    )
    .map_err(problem_error)
}

async fn load(state: &AppState, id: i32) -> Result<custom_formats::Model, CompatError> {
    db::custom_formats::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(CompatError::not_found)
}

async fn list_custom_formats(
    State(state): State<AppState>,
) -> Result<Json<Vec<CustomFormatResource>>, CompatError> {
    let rows = db::custom_formats::list(&state.db).await.map_err(failed)?;
    Ok(Json(rows.iter().map(resource).collect()))
}

async fn create_custom_format(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<Json<CustomFormatResource>, JsonRejection>,
) -> Result<(StatusCode, Json<CustomFormatResource>), CompatError> {
    let Json(body) = body.map_err(|error| CompatError::bad_request(error.body_text()))?;
    let attempted = body.name.clone();
    let values = prepare(body, None, false)?;
    let created = db::custom_formats::create(&state.db, values)
        .await
        .map_err(|error| format_error(error, &attempted))?;
    let event = Event::new("custom_format.created")
        .target("custom_format", created.id)
        .data(json!({ "name": created.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(resource(&created))))
}

async fn update_custom_format(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
    body: Result<Json<CustomFormatResource>, JsonRejection>,
) -> Result<Json<CustomFormatResource>, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::bad_request("invalid custom format id"))?;
    let Json(body) = body.map_err(|error| CompatError::bad_request(error.body_text()))?;
    let before = load(&state, id).await?;
    let attempted = body.name.clone();
    let values = prepare(body, before.trash_id.clone(), before.trash_synced)?;
    let updated = db::custom_formats::update(&state.db, id, values)
        .await
        .map_err(|error| format_error(error, &attempted))?;
    let changed = Changes::new()
        .field("name", &before.name, &updated.name)
        .field(
            "includeCustomFormatWhenRenaming",
            before.include_when_renaming,
            updated.include_when_renaming,
        )
        .field(
            "specifications",
            &before.specifications,
            &updated.specifications,
        );
    let event = Event::new("custom_format.updated")
        .target("custom_format", id)
        .data(changed.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(resource(&updated)))
}

async fn delete_custom_format(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
) -> Result<StatusCode, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::bad_request("invalid custom format id"))?;
    let current = load(&state, id).await?;
    db::custom_formats::delete(&state.db, id)
        .await
        .map_err(|error| format_error(error, &current.name))?;
    let event = Event::new("custom_format.deleted")
        .target("custom_format", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::OK)
}
