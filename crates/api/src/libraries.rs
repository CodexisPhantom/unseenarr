//! Libraries: named groups of root folders used to scope access
//! (docs/15-permissions.md, ADR 0012).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::libraries::{LibraryDetail, LibraryError};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::permission::Permission;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, Require, SettingsManage, SettingsRead, UsersManage};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::requests_settings::{MAX_EXPIRY_DAYS, MAX_OPEN_PER_USER};

const NAME_MAX: usize = 64;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    id: i32,
    name: String,
    root_folder_ids: Vec<i32>,
    created_at: String,
    updated_at: String,
}

impl From<LibraryDetail> for Library {
    fn from(detail: LibraryDetail) -> Self {
        Self {
            id: detail.library.id,
            name: detail.library.name,
            root_folder_ids: detail.root_folder_ids,
            created_at: detail.library.created_at,
            updated_at: detail.library.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct LibraryBody {
    name: String,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "libraries");
    Problem::internal()
}

fn library_error(error: LibraryError) -> Problem {
    match error {
        LibraryError::NotFound => Problem::not_found(),
        LibraryError::NameTaken => {
            Problem::conflict("library_name_taken", "A library has this name")
        }
        LibraryError::InUse => Problem::conflict(
            "library_in_use",
            "A root folder belongs to this library; move or remove the root folders first",
        ),
        LibraryError::Db(error) => failed(error),
    }
}

fn valid_name(raw: &str) -> Result<String, Problem> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be empty"));
    }
    if name.chars().count() > NAME_MAX {
        return Err(Problem::validation("name", "must be at most 64 characters"));
    }
    Ok(name.to_owned())
}

/// Every library visible to the caller, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/libraries",
    tag = "libraries",
    responses(
        (status = 200, description = "The libraries", body = Vec<Library>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_libraries(
    caller: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Library>>, Problem> {
    let rows = db::libraries::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        rows.into_iter()
            .filter(|detail| caller.allows_in_library(Permission::SettingsRead, detail.library.id))
            .map(Library::from)
            .collect(),
    ))
}

/// Libraries available for scoping user roles and direct grants, for callers
/// with `users:manage`.
#[utoipa::path(
    get,
    path = "/api/v1/assignable-libraries",
    tag = "users",
    responses(
        (status = 200, description = "The libraries", body = Vec<Library>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_assignable_libraries(
    caller: Require<UsersManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Library>>, Problem> {
    let rows = db::libraries::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        rows.into_iter()
            .filter(|detail| caller.allows_in_library(Permission::UsersManage, detail.library.id))
            .map(Library::from)
            .collect(),
    ))
}

/// Creates a new library. Requires server-wide `settings:manage`.
#[utoipa::path(
    post,
    path = "/api/v1/libraries",
    tag = "libraries",
    request_body = LibraryBody,
    responses(
        (status = 201, description = "The new library", body = Library),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_library(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<LibraryBody>,
) -> Result<(StatusCode, Json<Library>), Problem> {
    if !caller.has_all_libraries(Permission::SettingsManage) {
        return Err(Problem::forbidden(Permission::SettingsManage));
    }
    let name = valid_name(&body.name)?;
    let created = db::libraries::create(&state.db, name)
        .await
        .map_err(library_error)?;
    let event = Event::new("library.created")
        .target("library", created.library.id)
        .data(json!({ "name": created.library.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

/// Renames a library.
#[utoipa::path(
    patch,
    path = "/api/v1/libraries/{id}",
    tag = "libraries",
    params(("id" = i32, Path, description = "Library id")),
    request_body = LibraryBody,
    responses(
        (status = 200, description = "The renamed library", body = Library),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such library", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_library(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<LibraryBody>,
) -> Result<Json<Library>, Problem> {
    if !caller.allows_in_library(Permission::SettingsManage, id) {
        return Err(Problem::not_found());
    }
    let name = valid_name(&body.name)?;
    let before = db::libraries::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let updated = db::libraries::rename(&state.db, id, name)
        .await
        .map_err(library_error)?;
    let event = Event::new("library.updated").target("library", id).data(
        Changes::new()
            .field("name", &before.library.name, &updated.library.name)
            .into_data(),
    );
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(updated.into()))
}

/// Deletes an empty library. Any scoped user grants referencing this library
/// lose access to it without escalating to all libraries.
#[utoipa::path(
    delete,
    path = "/api/v1/libraries/{id}",
    tag = "libraries",
    params(("id" = i32, Path, description = "Library id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such library", body = Problem),
        (status = 409, description = "A root folder belongs to this library", body = Problem),
    )
)]
pub async fn delete_library(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    if !caller.allows_in_library(Permission::SettingsManage, id) {
        return Err(Problem::not_found());
    }
    let current = db::libraries::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let affected_users = db::libraries::users_scoped_to_library(&state.db, id)
        .await
        .map_err(failed)?;
    db::libraries::delete(&state.db, id)
        .await
        .map_err(library_error)?;
    for user_id in affected_users {
        state.publish_permissions_changed(&user_id);
    }
    let event = Event::new("library.deleted")
        .target("library", id)
        .data(json!({ "name": current.library.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The request limits of a library: the stored overrides and the limits in force.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRequestLimits {
    /// Open requests one user may hold in this library. Null means the global setting applies.
    max_open_per_user: Option<i32>,
    /// Days a pending request stays open. Null means the global setting applies.
    expiry_days: Option<i32>,
    /// The global open-request limit, used when the library override is null.
    global_max_open_per_user: i64,
    /// The global expiry window, used when the library override is null.
    global_expiry_days: i64,
    /// The open-request limit in force for this library. Zero is unlimited.
    effective_max_open_per_user: i64,
    /// The expiry window in force for this library, in days. Zero means never.
    effective_expiry_days: i64,
}

/// Changes the request limits of a library. An absent field keeps the stored
/// override; `null` removes it and uses the global setting.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRequestLimitsPatch {
    /// Absent keeps the override; null removes it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    max_open_per_user: Option<Option<i32>>,
    /// Absent keeps the override; null removes it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    expiry_days: Option<Option<i32>>,
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn ensure_library_manage_permission(caller: &Caller, id: i32) -> Result<(), Problem> {
    if !caller.allows_in_library(Permission::SettingsManage, id) {
        return Err(Problem::not_found());
    }
    Ok(())
}

async fn ensure_library_manage(state: &AppState, caller: &Caller, id: i32) -> Result<(), Problem> {
    ensure_library_manage_permission(caller, id)?;
    db::libraries::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    Ok(())
}

async fn request_limits(state: &AppState, id: i32) -> Result<LibraryRequestLimits, Problem> {
    let row = db::requests::limit_for_library(&state.db, id)
        .await
        .map_err(failed)?;
    let (global_max_open_per_user, global_expiry_days) =
        crate::requests_settings::global_limits(state).await?;
    let max_open_per_user = row.as_ref().and_then(|row| row.max_open_per_user);
    let expiry_days = row.as_ref().and_then(|row| row.expiry_days);
    let effective_max_open_per_user =
        max_open_per_user.map_or(global_max_open_per_user, |value| i64::from(value).max(0));
    let effective_expiry_days = expiry_days.map_or(global_expiry_days, |value| {
        i64::from(value).clamp(0, db::requests::MAX_EXPIRY_DAYS_FOR_SECONDS)
    });
    Ok(LibraryRequestLimits {
        max_open_per_user,
        expiry_days,
        global_max_open_per_user,
        global_expiry_days,
        effective_max_open_per_user,
        effective_expiry_days,
    })
}

/// The request limits of a library.
#[utoipa::path(
    get,
    path = "/api/v1/libraries/{id}/request-limits",
    tag = "libraries",
    params(("id" = i32, Path, description = "Library id")),
    responses(
        (status = 200, description = "The limits", body = LibraryRequestLimits),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such library", body = Problem),
    )
)]
pub async fn get_library_request_limits(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<LibraryRequestLimits>, Problem> {
    ensure_library_manage(&state, &caller, id).await?;
    request_limits(&state, id).await.map(Json)
}

/// Changes the request limits of a library.
#[utoipa::path(
    put,
    path = "/api/v1/libraries/{id}/request-limits",
    tag = "libraries",
    params(("id" = i32, Path, description = "Library id")),
    request_body = LibraryRequestLimitsPatch,
    responses(
        (status = 200, description = "The limits after the change", body = LibraryRequestLimits),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such library", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_library_request_limits(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<LibraryRequestLimitsPatch>,
) -> Result<Json<LibraryRequestLimits>, Problem> {
    ensure_library_manage_permission(&caller, id)?;
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    if !db::libraries::exists(&txn, id).await.map_err(failed)? {
        return Err(Problem::not_found());
    }
    if let Some(Some(value)) = body.max_open_per_user
        && !(0..=MAX_OPEN_PER_USER).contains(&i64::from(value))
    {
        return Err(Problem::validation(
            "maxOpenPerUser",
            &format!("must be between 0 and {MAX_OPEN_PER_USER}"),
        ));
    }
    if let Some(Some(value)) = body.expiry_days
        && !(0..=MAX_EXPIRY_DAYS).contains(&i64::from(value))
    {
        return Err(Problem::validation(
            "expiryDays",
            &format!("must be between 0 and {MAX_EXPIRY_DAYS}"),
        ));
    }

    let before = db::requests::limit_for_library(&txn, id)
        .await
        .map_err(failed)?;
    let before_max = before.as_ref().and_then(|row| row.max_open_per_user);
    let before_expiry = before.as_ref().and_then(|row| row.expiry_days);
    let after_max = body.max_open_per_user.unwrap_or(before_max);
    let after_expiry = body.expiry_days.unwrap_or(before_expiry);
    let changed = before_max != after_max || before_expiry != after_expiry;
    if changed {
        db::requests::set_limit(&txn, id, after_max, after_expiry)
            .await
            .map_err(failed)?;
    }
    txn.commit().await.map_err(failed)?;
    if changed {
        let event = Event::new("library.updated").target("library", id).data(
            Changes::new()
                .field("maxOpenPerUser", before_max, after_max)
                .field("expiryDays", before_expiry, after_expiry)
                .into_data(),
        );
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    }

    request_limits(&state, id).await.map(Json)
}
