//! Radarr v3 `/customformat` compatibility routes used by Recyclarr
//! (docs/14-compatibility.md, section D).

use arr_compat::radarr::dto::{
    CustomFormatResource, QualityDefinitionResource, QualityProfileResource,
};
use arr_compat::radarr::map::{
    self, CustomFormatView, ProfileFormatScoreView, ProfileView, QualityDefinitionView,
};
use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use db::custom_formats::{CustomFormatError, Values};
use db::entities::custom_formats;
use db::profiles::ProfileError;
use db::quality_definitions::Values as QualityDefinitionValues;
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::Item;
use unseenarr_core::quality::{Quality, SizeLimits};

use crate::AppState;
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatJson, CompatRouter, ValidationFailure};
use crate::compat_addresses::CompatAddress;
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
            Permission::ProfilesRead,
            Method::GET,
            "/customformat/schema",
            custom_format_schema,
        )
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/customformat/{id}",
            get_custom_format,
        )
        .require(
            Permission::ProfilesManage,
            Method::POST,
            "/customformat",
            create_custom_format,
        )
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/qualityprofile/{id}",
            get_quality_profile,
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
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/qualitydefinition",
            list_quality_definitions,
        )
        .require(
            Permission::ProfilesManage,
            Method::PUT,
            "/qualitydefinition/update",
            update_quality_definitions,
        )
}

fn failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "radarr compat custom formats");
    CompatError::internal()
}

async fn custom_format_schema()
-> Json<Vec<arr_compat::radarr::dto::CustomFormatSpecificationSchema>> {
    Json(map::custom_format_schema())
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
        // No `errors[]` list to carry over: keep the message (and the native
        // stable code) in a one-element Radarr validation array, like every
        // other compat 400 (docs/14, section D).
        409 => CompatError::validation_errors(vec![
            ValidationFailure::new("", problem.title).error_code(problem.code),
        ]),
        400 | 422 => CompatError::validation_errors(vec![
            ValidationFailure::new("", problem.detail.unwrap_or(problem.title))
                .error_code(problem.code),
        ]),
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
        db::custom_formats::MOVIE.to_owned(),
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

async fn get_custom_format(
    State(state): State<AppState>,
    path: Result<Path<i32>, PathRejection>,
) -> Result<Json<CustomFormatResource>, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
    Ok(Json(resource(&load(&state, id).await?)))
}

async fn get_quality_profile(
    State(state): State<AppState>,
    address: CompatAddress,
    path: Result<Path<i32>, PathRejection>,
) -> Result<Json<QualityProfileResource>, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
    let model = db::profiles::find(&state.db, id)
        .await
        .map_err(failed)?
        .filter(|profile| profile.media_kind == db::profiles::MOVIE)
        .filter(|_| !address.named() || address.contains(id))
        .ok_or_else(CompatError::not_found)?;
    Ok(Json(profile_response(&state, model).await?))
}

async fn create_custom_format(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<CompatJson<CustomFormatResource>, CompatError>,
) -> Result<(StatusCode, Json<CustomFormatResource>), CompatError> {
    let CompatJson(body) = body?;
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
    body: Result<CompatJson<CustomFormatResource>, CompatError>,
) -> Result<(StatusCode, Json<CustomFormatResource>), CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
    let CompatJson(body) = body?;
    let attempted = body.name.clone();
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<(custom_formats::Model, custom_formats::Model), CompatError> = async {
        let before = db::custom_formats::find(&txn, id)
            .await
            .map_err(failed)?
            .ok_or_else(CompatError::not_found)?;
        let values = prepare(
            body,
            before.include_when_renaming,
            before.trash_id.clone(),
            before.trash_synced,
        )?;
        let updated = db::custom_formats::update_in(&txn, id, values)
            .await
            .map_err(|error| format_error(error, &attempted))?;
        Ok((before, updated))
    }
    .await;
    let (before, updated) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            let _ = txn.rollback().await;
            return Err(problem);
        }
    };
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
    Ok((StatusCode::ACCEPTED, Json(resource(&updated))))
}

async fn delete_custom_format(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
) -> Result<StatusCode, CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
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
        ProfileError::FormatKindMismatch => {
            CompatError::validation("formatItems", "must reference movie custom formats")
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
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<QualityProfileResource>, CompatError>,
) -> Result<(StatusCode, Json<QualityProfileResource>), CompatError> {
    if address.named() {
        return Err(CompatError::bad_request(
            "Quality profiles cannot be created through a named server address because the address reads only the profiles assigned to it. Use the unnamed /radarr/api/v3 address for Recyclarr.",
        ));
    }
    let CompatJson(body) = body?;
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
    address: CompatAddress,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
    body: Result<CompatJson<QualityProfileResource>, CompatError>,
) -> Result<(StatusCode, Json<QualityProfileResource>), CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
    let CompatJson(body) = body?;
    let existing = db::profiles::find(&state.db, id)
        .await
        .map_err(failed)?
        .filter(|profile| profile.media_kind == db::profiles::MOVIE)
        .filter(|_| !address.named() || address.contains(id))
        .ok_or_else(CompatError::not_found)?;
    let quality_sizes = existing.quality_sizes.clone();
    let before = profile_response(&state, existing).await?;
    let mut values = profile_values(&body)?;
    values.quality_sizes = quality_sizes;
    let updated = db::profiles::update(&state.db, id, values)
        .await
        .map_err(profile_error)?;
    let after = profile_response(&state, updated).await?;
    let changed = Changes::new()
        .field("name", &before.name, &after.name)
        .field(
            "upgradeAllowed",
            before.upgrade_allowed,
            after.upgrade_allowed,
        )
        .field("cutoff", before.cutoff, after.cutoff)
        .field("items", &before.items, &after.items)
        .field("language", &before.language, &after.language)
        .field(
            "minFormatScore",
            before.min_format_score,
            after.min_format_score,
        )
        .field(
            "cutoffFormatScore",
            before.cutoff_format_score,
            after.cutoff_format_score,
        )
        .field(
            "minUpgradeFormatScore",
            before.min_upgrade_format_score,
            after.min_upgrade_format_score,
        )
        .field("formatItems", &before.format_items, &after.format_items);
    let event = Event::new("quality_profile.updated")
        .target("quality_profile", id)
        .data(changed.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::ACCEPTED, Json(after)))
}

fn quality_definition_resources(
    rows: Vec<db::entities::quality_definitions::Model>,
) -> Vec<QualityDefinitionResource> {
    let mut known: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let position = Quality::ALL
                .iter()
                .position(|quality| quality.id() == row.quality_id)?;
            Some((position, row))
        })
        .collect();
    known.sort_by_key(|(position, _)| *position);
    (1..)
        .zip(known)
        .map(|(position, (_, row))| {
            map::quality_definition(&QualityDefinitionView {
                id: position,
                quality_id: row.quality_id,
                title: row.title,
                weight: position,
                min_size: row.min_size,
                preferred_size: row.preferred_size,
                max_size: row.max_size,
            })
        })
        .collect()
}

async fn list_quality_definitions(
    State(state): State<AppState>,
) -> Result<Json<Vec<QualityDefinitionResource>>, CompatError> {
    let rows = db::quality_definitions::list(&state.db)
        .await
        .map_err(failed)?;
    Ok(Json(quality_definition_resources(rows)))
}

async fn update_quality_definitions(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<CompatJson<Vec<QualityDefinitionResource>>, CompatError>,
) -> Result<Json<Vec<QualityDefinitionResource>>, CompatError> {
    let CompatJson(items) = body?;
    // Validate the whole request first: one invalid entry must not leave the
    // earlier ones written.
    let mut updates = Vec::with_capacity(items.len());
    for item in items {
        let quality_id = item.quality.id;
        let Some(current) = db::quality_definitions::find(&state.db, quality_id)
            .await
            .map_err(failed)?
        else {
            return Err(CompatError::not_found());
        };
        let title = match item.title.trim() {
            "" => current.title.clone(),
            title => title.to_owned(),
        };
        let values = QualityDefinitionValues {
            title,
            min_size: item.min_size.unwrap_or(current.min_size),
            preferred_size: item.preferred_size,
            max_size: item.max_size,
        };
        let limits = SizeLimits {
            min: values.min_size,
            preferred: values.preferred_size,
            max: values.max_size,
        };
        if let Err(error) = limits.validate() {
            return Err(CompatError::validation(error.field, error.message));
        }
        updates.push((quality_id, current, values));
    }
    let batch = updates
        .iter()
        .map(|(quality_id, _, values)| (*quality_id, values.clone()))
        .collect();
    let Some(applied) = db::quality_definitions::update_all(&state.db, batch)
        .await
        .map_err(failed)?
    else {
        return Err(CompatError::not_found());
    };
    for ((quality_id, current, _), updated) in updates.into_iter().zip(applied) {
        let changes = Changes::new()
            .field("title", &current.title, &updated.title)
            .field("minSize", current.min_size, updated.min_size)
            .field(
                "preferredSize",
                current.preferred_size,
                updated.preferred_size,
            )
            .field("maxSize", current.max_size, updated.max_size);
        let data = changes.into_data();
        if data.as_object().is_some_and(serde_json::Map::is_empty) {
            continue;
        }
        let event = Event::new("quality_definition.updated")
            .target("quality_definition", quality_id)
            .data(data);
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    }
    // Upstream answers 200 with the updated definitions, not an empty body.
    let rows = db::quality_definitions::list(&state.db)
        .await
        .map_err(failed)?;
    Ok(Json(quality_definition_resources(rows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_without_errors_becomes_one_element_validation_array() {
        // 409 conflict carries its title and native stable code.
        assert_eq!(
            problem_error(Problem::conflict(
                "name_taken",
                "A custom format has this name"
            )),
            CompatError::validation_errors(vec![
                ValidationFailure::new("", "A custom format has this name")
                    .error_code("name_taken"),
            ])
        );

        // 400 without a detail carries the title.
        assert_eq!(
            problem_error(Problem::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Bad request"
            )),
            CompatError::validation_errors(vec![
                ValidationFailure::new("", "Bad request").error_code("bad_request"),
            ])
        );

        // 422 with a detail carries the detail.
        let mut problem = Problem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Validation failed",
        );
        problem.detail = Some("name must not be empty".to_owned());
        assert_eq!(
            problem_error(problem),
            CompatError::validation_errors(vec![
                ValidationFailure::new("", "name must not be empty").error_code("validation"),
            ])
        );
    }

    #[test]
    fn problem_with_errors_and_not_found_keep_existing_mapping() {
        let problem = Problem::validation("name", "must not be empty");
        assert_eq!(
            problem_error(problem),
            CompatError::validation_errors(vec![ValidationFailure::new(
                "name",
                "must not be empty"
            )])
        );
        assert_eq!(
            problem_error(Problem::not_found()),
            CompatError::not_found()
        );
    }
}
