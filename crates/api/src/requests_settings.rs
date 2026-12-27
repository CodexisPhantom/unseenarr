//! Request settings (docs/10-configuration.md): the global open-request limit
//! and expiry window. A library can override both through its request limits.

use axum::Json;
use axum::extract::State;
use db::requests::{
    DEFAULT_EXPIRY_DAYS, DEFAULT_MAX_OPEN_PER_USER, EXPIRY_DAYS_KEY, MAX_OPEN_PER_USER_KEY,
};
use db::settings::set_i64;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

pub(crate) const MAX_OPEN_PER_USER: i64 = 1_000_000;
pub(crate) const MAX_EXPIRY_DAYS: i64 = 3650;

/// The global request settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestSettings {
    /// Open requests one user may hold in one library. Zero is unlimited.
    max_open_per_user: i64,
    /// Days a pending request stays open. Zero means it never expires.
    expiry_days: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestSettingsPatch {
    max_open_per_user: Option<i64>,
    expiry_days: Option<i64>,
}

const FIELDS: [(&str, &str); 2] = [
    ("maxOpenPerUser", MAX_OPEN_PER_USER_KEY),
    ("expiryDays", EXPIRY_DAYS_KEY),
];

const RANGES: [(i64, i64); 2] = [(0, MAX_OPEN_PER_USER), (0, MAX_EXPIRY_DAYS)];

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "request settings");
    Problem::internal()
}

async fn setting(state: &AppState, key: &str, default: i64) -> Result<i64, Problem> {
    let from_env = state
        .settings_overrides
        .get(key)
        .and_then(|raw| raw.expose().trim().parse::<i64>().ok());
    let value = match from_env {
        Some(value) => Some(value),
        None => db::settings::get_i64(&state.db, key)
            .await
            .map_err(internal)?,
    };
    Ok(value.unwrap_or(default).max(0))
}

pub(crate) async fn global_limits(state: &AppState) -> Result<(i64, i64), Problem> {
    let max_open_per_user =
        setting(state, MAX_OPEN_PER_USER_KEY, DEFAULT_MAX_OPEN_PER_USER).await?;
    let expiry_days = setting(state, EXPIRY_DAYS_KEY, DEFAULT_EXPIRY_DAYS)
        .await?
        .min(db::requests::MAX_EXPIRY_DAYS_FOR_SECONDS);
    Ok((max_open_per_user, expiry_days))
}

async fn current(state: &AppState) -> Result<RequestSettings, Problem> {
    let (max_open_per_user, expiry_days) = global_limits(state).await?;
    Ok(RequestSettings {
        max_open_per_user,
        expiry_days,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The global request settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/requests",
    operation_id = "get_request_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = RequestSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<RequestSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the global request settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/requests",
    operation_id = "update_request_settings",
    tag = "settings",
    request_body = RequestSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = RequestSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<RequestSettingsPatch>,
) -> Result<Json<RequestSettings>, Problem> {
    let sent = [body.max_open_per_user, body.expiry_days];
    for (((field, key), value), (low, high)) in FIELDS.iter().zip(sent).zip(RANGES) {
        let Some(value) = value else { continue };
        if state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
        if !(low..=high).contains(&value) {
            return Err(Problem::validation(
                field,
                &format!("must be between {low} and {high}"),
            ));
        }
    }

    let before = current(&state).await?;
    if let Some(value) = body.max_open_per_user {
        set_i64(&state.db, MAX_OPEN_PER_USER_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.expiry_days {
        set_i64(&state.db, EXPIRY_DAYS_KEY, value)
            .await
            .map_err(internal)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field(
            "maxOpenPerUser",
            before.max_open_per_user,
            after.max_open_per_user,
        )
        .field("expiryDays", before.expiry_days, after.expiry_days);
    let event = Event::new("setting.updated")
        .target("setting", "requests")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
