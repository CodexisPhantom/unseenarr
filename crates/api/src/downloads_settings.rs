//! Download settings (docs/10-configuration.md): the stall timeout and the
//! compatibility API refresh floor.

use axum::Json;
use axum::extract::State;
use db::settings::set_i64;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::downloads::{
    COMPAT_REFRESH_INTERVAL_KEY, DEFAULT_COMPAT_REFRESH_INTERVAL_SECONDS, DEFAULT_STALLED_MINUTES,
    MAX_COMPAT_REFRESH_INTERVAL_SECONDS, MAX_STALLED_MINUTES, STALLED_KEY,
};
use crate::error::Problem;

const MAX_CONFIGURED_STALLED_MINUTES: i64 = 525_600;

/// The download settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSettings {
    /// Minutes without progress before a download fails. Zero turns the check off.
    stalled_timeout_minutes: i64,
    /// Minimum seconds between compat-triggered download client polls and how
    /// long compat queue reads reuse live status. Zero turns both bounds off.
    compat_refresh_interval_seconds: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSettingsPatch {
    stalled_timeout_minutes: Option<i64>,
    compat_refresh_interval_seconds: Option<i64>,
}

const FIELDS: [(&str, &str); 2] = [
    ("stalledTimeoutMinutes", STALLED_KEY),
    ("compatRefreshIntervalSeconds", COMPAT_REFRESH_INTERVAL_KEY),
];

const RANGES: [(i64, i64); 2] = [
    (0, MAX_CONFIGURED_STALLED_MINUTES),
    (0, MAX_COMPAT_REFRESH_INTERVAL_SECONDS),
];

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "download settings");
    Problem::internal()
}

async fn stalled_minutes(state: &AppState) -> Result<i64, Problem> {
    let minutes = if let Some(raw) = state.settings_overrides.get(STALLED_KEY) {
        raw.expose()
            .trim()
            .parse::<i64>()
            .unwrap_or(DEFAULT_STALLED_MINUTES)
    } else {
        db::settings::get_i64(&state.db, STALLED_KEY)
            .await
            .map_err(internal)?
            .unwrap_or(DEFAULT_STALLED_MINUTES)
    };
    Ok(minutes.clamp(0, MAX_STALLED_MINUTES))
}

async fn current(state: &AppState) -> Result<DownloadSettings, Problem> {
    Ok(DownloadSettings {
        stalled_timeout_minutes: stalled_minutes(state).await?,
        compat_refresh_interval_seconds: crate::bounded_i64_setting_checked(
            state,
            COMPAT_REFRESH_INTERVAL_KEY,
            0,
            MAX_COMPAT_REFRESH_INTERVAL_SECONDS,
            DEFAULT_COMPAT_REFRESH_INTERVAL_SECONDS,
        )
        .await?,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The download settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/downloads",
    operation_id = "get_download_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = DownloadSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<DownloadSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the download settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/downloads",
    operation_id = "update_download_settings",
    tag = "settings",
    request_body = DownloadSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = DownloadSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<DownloadSettingsPatch>,
) -> Result<Json<DownloadSettings>, Problem> {
    let sent = [
        body.stalled_timeout_minutes,
        body.compat_refresh_interval_seconds,
    ];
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
    if let Some(value) = body.stalled_timeout_minutes {
        set_i64(&state.db, STALLED_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.compat_refresh_interval_seconds {
        set_i64(&state.db, COMPAT_REFRESH_INTERVAL_KEY, value)
            .await
            .map_err(internal)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field(
            "stalledTimeoutMinutes",
            before.stalled_timeout_minutes,
            after.stalled_timeout_minutes,
        )
        .field(
            "compatRefreshIntervalSeconds",
            before.compat_refresh_interval_seconds,
            after.compat_refresh_interval_seconds,
        );
    let event = Event::new("setting.updated")
        .target("setting", "downloads")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
