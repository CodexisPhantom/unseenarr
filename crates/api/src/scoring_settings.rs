//! Global release scoring settings (issue #333, docs/07-release-scoring.md,
//! docs/10-configuration.md): the protocol preference a quality profile
//! inherits when it sets none of its own, and the configured Usenet
//! retention limit in days. A profile can override the preference, and an
//! indexer can advertise a shorter retention in its Newznab caps; scoring
//! applies them in `crates/core/src/scoring.rs`.

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use unseenarr_core::scoring::ProtocolPreference;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting for the protocol preference profiles inherit.
pub const PROTOCOL_PREFERENCE_KEY: &str = "scoring.protocol_preference";
/// Setting for the configured Usenet retention limit, in days. Zero means
/// no configured limit.
pub const RETENTION_DAYS_KEY: &str = "scoring.retention_days";
/// Default retention for the setting, in days. Zero sets no limit.
pub const DEFAULT_RETENTION_DAYS: i64 = 0;

/// The global scoring settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScoringSettings {
    /// Protocol preference inherited by profiles that set none.
    protocol_preference: String,
    /// Configured Usenet retention limit in days. Zero sets no limit.
    retention_days: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScoringPatch {
    protocol_preference: Option<String>,
    retention_days: Option<i64>,
}

const FIELDS: [(&str, &str); 2] = [
    ("protocolPreference", PROTOCOL_PREFERENCE_KEY),
    ("retentionDays", RETENTION_DAYS_KEY),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "scoring settings");
    Problem::internal()
}

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "Change {} in the environment instead.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

async fn preference(state: &AppState) -> ProtocolPreference {
    let stored = if let Some(raw) = state.settings_overrides.get(PROTOCOL_PREFERENCE_KEY) {
        Some(raw.expose().trim().to_owned())
    } else {
        db::settings::get_string(&state.db, PROTOCOL_PREFERENCE_KEY)
            .await
            .ok()
            .flatten()
    };
    match stored.as_deref().and_then(ProtocolPreference::parse) {
        Some(preference) => preference,
        None => {
            if let Some(raw) = stored.as_deref().filter(|raw| !raw.is_empty()) {
                tracing::warn!(value = %raw, "ignoring unreadable scoring.protocol_preference");
            }
            ProtocolPreference::default()
        }
    }
}

async fn retention(state: &AppState) -> i64 {
    let value = if let Some(raw) = state.settings_overrides.get(RETENTION_DAYS_KEY) {
        raw.expose().trim().parse::<i64>().ok()
    } else {
        db::settings::get_i64(&state.db, RETENTION_DAYS_KEY)
            .await
            .ok()
            .flatten()
    };
    value
        .filter(|days| *days >= 0)
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

/// The global protocol preference profiles inherit.
pub(crate) async fn protocol_preference(state: &AppState) -> ProtocolPreference {
    preference(state).await
}

/// The configured Usenet retention limit, or `None` for no limit.
pub(crate) async fn retention_days(state: &AppState) -> Option<u32> {
    let days = retention(state).await;
    u32::try_from(days).ok().filter(|days| *days > 0)
}

async fn current(state: &AppState) -> ScoringSettings {
    ScoringSettings {
        protocol_preference: preference(state).await.as_str().to_owned(),
        retention_days: retention(state).await,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    }
}

/// The global scoring settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/scoring",
    operation_id = "get_scoring_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = ScoringSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Json<ScoringSettings> {
    Json(current(&state).await)
}

/// Changes the global scoring settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/scoring",
    operation_id = "update_scoring_settings",
    tag = "settings",
    request_body = ScoringPatch,
    responses(
        (status = 200, description = "The settings after the change", body = ScoringSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ScoringPatch>,
) -> Result<Json<ScoringSettings>, Problem> {
    let refused = |key: &str, present: bool| -> Result<(), Problem> {
        if present && state.settings_overrides.contains(key) {
            Err(overridden(key))
        } else {
            Ok(())
        }
    };
    refused(
        PROTOCOL_PREFERENCE_KEY,
        body.protocol_preference.is_some(),
    )?;
    refused(RETENTION_DAYS_KEY, body.retention_days.is_some())?;
    if let Some(value) = body.protocol_preference.as_deref()
        && ProtocolPreference::parse(value).is_none()
    {
        return Err(Problem::validation(
            "protocolPreference",
            "must be one of none, prefer_usenet, prefer_torrent, only_usenet, only_torrent",
        ));
    }
    if let Some(value) = body.retention_days
        && !(0..=3650).contains(&value)
    {
        return Err(Problem::validation(
            "retentionDays",
            "must be between 0 and 3650",
        ));
    }

    let before = current(&state).await;
    if let Some(value) = body.protocol_preference.as_deref() {
        db::settings::set_string(&state.db, PROTOCOL_PREFERENCE_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.retention_days {
        db::settings::set_i64(&state.db, RETENTION_DAYS_KEY, value)
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await;

    let changes = Changes::new()
        .field(
            "protocolPreference",
            &before.protocol_preference,
            &after.protocol_preference,
        )
        .field("retentionDays", before.retention_days, after.retention_days);
    let event = Event::new("setting.updated")
        .target("setting", "scoring")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
