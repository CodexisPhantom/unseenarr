//! Radarr v3 `/customformat` compatibility routes used by Recyclarr
//! (docs/14-compatibility.md, section D).

use arr_compat::radarr::dto::{CustomFormatResource, QualityProfileResource};
use arr_compat::radarr::map::{self, CustomFormatView, ProfileFormatScoreView, ProfileView};
use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use db::custom_formats::{CustomFormatError, Values};
use db::entities::custom_formats;
use db::profiles::ProfileError;
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::Item;
use unseenarr_core::quality::Quality;

use crate::AppState;
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatRouter, ValidationFailure};
use crate::custom_formats::{CustomFormatSpecification, validate_and_prepare};
use crate::error::Problem;
use crate::profiles::{NewQualityProfile, checked};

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
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/qualityprofile/schema",
            quality_profile_schema,
        )
        .require(
            Permission::ProfilesManage,
            Method::POST,
            "/qualityprofile",
            create_quality_profile,
        )
        .require(
            Permission::ProfilesManage,
            Method::PUT,
            "/qualityprofile/{id}",
            update_quality_profile,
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
    if !problem.errors.is_empty() {
        return CompatError::validation_errors(
            problem
                .errors
                .into_iter()
                .map(|error| ValidationFailure::new(error.field, error.message))
                .collect(),
        );
    }
    match problem.status {
        404 => CompatError::not_found(),
        409 => CompatError::bad_request(problem.title),
        400 | 422 => CompatError::bad_request(problem.detail.unwrap_or(problem.title)),
        _ => failed(format!("{}: {}", problem.status, problem.title)),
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
    include_when_renaming_default: bool,
    trash_id: Option<String>,
    trash_synced: bool,
) -> Result<Values, CompatError> {
    let specifications = specifications_of(&body)?;
    validate_and_prepare(
        body.name,
        body.include_custom_format_when_renaming
            .unwrap_or(include_when_renaming_default),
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
    let values = prepare(body, false, None, false)?;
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
    let values = prepare(
        body,
        before.include_when_renaming,
        before.trash_id.clone(),
        before.trash_synced,
    )?;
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

fn profile_error(error: ProfileError) -> CompatError {
    match error {
        ProfileError::NotFound => CompatError::not_found(),
        ProfileError::NameTaken => CompatError::validation_errors(vec![
            ValidationFailure::new("name", "A quality profile with this name already exists")
                .error_code("ProfileExistsValidator"),
        ]),
        ProfileError::InUse => CompatError::bad_request("A movie uses this quality profile"),
        ProfileError::UnknownCustomFormat => {
            CompatError::validation("formatItems", "must reference existing custom formats")
        }
        ProfileError::Db(error) => failed(error),
    }
}

/// The database values of a Radarr profile body, after the same checks as
/// Unseenarr's own API.
fn profile_values(body: &QualityProfileResource) -> Result<db::profiles::Values, CompatError> {
    let language = map::language_code(&body.language).ok_or_else(|| {
        CompatError::validation_errors(vec![
            ValidationFailure::new("language", "Unknown language id")
                .attempted_value(body.language.id),
        ])
    })?;
    let scores = body
        .format_items
        .iter()
        .map(|entry| (entry.format, entry.score))
        .collect();
    checked(NewQualityProfile::from_compat(
        body.name.clone(),
        body.upgrade_allowed,
        body.cutoff,
        map::profile_items(body),
        language,
        body.min_format_score,
        body.cutoff_format_score,
        body.min_upgrade_format_score,
        scores,
    ))
    .map_err(problem_error)
}

async fn profile_response(
    state: &AppState,
    model: db::entities::quality_profiles::Model,
) -> Result<QualityProfileResource, CompatError> {
    let scores = db::profiles::format_scores(&state.db, model.id)
        .await
        .map_err(failed)?;
    crate::radarr::profile_resource(model, scores)
}

async fn quality_profile_schema(
    State(state): State<AppState>,
) -> Result<Json<QualityProfileResource>, CompatError> {
    let formats = db::custom_formats::list(&state.db).await.map_err(failed)?;
    Ok(Json(map::quality_profile(&ProfileView {
        id: 0,
        name: "Any".to_owned(),
        upgrade_allowed: true,
        cutoff_quality_id: 0,
        items: Quality::ALL
            .iter()
            .map(|quality| Item::Quality {
                quality_id: quality.id(),
                allowed: false,
            })
            .collect(),
        language: "any".to_owned(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_format_score: 1,
        format_scores: formats
            .into_iter()
            .map(|format| ProfileFormatScoreView {
                custom_format_id: format.id,
                name: format.name,
                score: 0,
            })
            .collect(),
    })))
}

async fn create_quality_profile(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<Json<QualityProfileResource>, JsonRejection>,
) -> Result<(StatusCode, Json<QualityProfileResource>), CompatError> {
    let Json(body) = body.map_err(|error| CompatError::bad_request(error.body_text()))?;
    let values = profile_values(&body)?;
    let created = db::profiles::create(&state.db, values)
        .await
        .map_err(profile_error)?;
    let event = Event::new("quality_profile.created")
        .target("quality_profile", created.id)
        .data(json!({ "name": created.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((
        StatusCode::CREATED,
        Json(profile_response(&state, created).await?),
    ))
}

async fn update_quality_profile(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
    body: Result<Json<QualityProfileResource>, JsonRejection>,
) -> Result<Json<QualityProfileResource>, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::bad_request("invalid quality profile id"))?;
    let Json(body) = body.map_err(|error| CompatError::bad_request(error.body_text()))?;
    db::profiles::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(CompatError::not_found)?;
    let values = profile_values(&body)?;
    let updated = db::profiles::update(&state.db, id, values)
        .await
        .map_err(profile_error)?;
    let event = Event::new("quality_profile.updated")
        .target("quality_profile", id)
        .data(json!({ "name": updated.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(profile_response(&state, updated).await?))
}
