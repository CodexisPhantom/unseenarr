//! Task and automation settings (docs/10-configuration.md): the pause for
//! automatic searches and RSS, and the intervals of the scheduled tasks that
//! do not have a settings route of their own.

use axum::Json;
use axum::extract::State;
use db::settings::{set_bool, set_i64};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::automation::PAUSED_KEY;
use crate::error::Problem;

const DEFAULT_RSS_SYNC_MINUTES: i64 = crate::rss::DEFAULT_RSS_SYNC_MINUTES as i64;
const DEFAULT_MISSING_SEARCH_HOURS: i64 =
    crate::missing_search::DEFAULT_MISSING_SEARCH_HOURS as i64;
const DEFAULT_METADATA_REFRESH_HOURS: i64 = crate::scheduler::DEFAULT_METADATA_REFRESH_HOURS as i64;
const DEFAULT_SUBTITLE_SEARCH_HOURS: i64 = crate::scheduler::DEFAULT_SUBTITLE_SEARCH_HOURS as i64;
const DEFAULT_DISK_SCAN_HOURS: i64 = crate::library::DEFAULT_DISK_SCAN_HOURS as i64;
const DEFAULT_REQUESTS_EXPIRE_HOURS: i64 = crate::requests::DEFAULT_EXPIRE_HOURS as i64;
const DEFAULT_TRASH_SYNC_HOURS: i64 = 24;
const MAX_RSS_MINUTES: i64 = 525_600;
const MAX_HOURS: i64 = 8760;

/// The automation and task settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskSettings {
    /// When true, automatic searches and RSS are skipped. Manual search still runs.
    paused: bool,
    /// Minutes between RSS sync runs.
    rss_sync_interval_minutes: i64,
    /// Hours between missing-search runs.
    missing_search_interval_hours: i64,
    /// Hours between metadata refresh runs.
    metadata_refresh_interval_hours: i64,
    /// Hours between subtitle search runs.
    subtitle_search_interval_hours: i64,
    /// Hours between disk scan runs.
    disk_scan_interval_hours: i64,
    /// Hours between request expiry runs.
    requests_expire_interval_hours: i64,
    /// Hours between TRaSH guide sync runs.
    trash_sync_interval_hours: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskSettingsPatch {
    paused: Option<bool>,
    rss_sync_interval_minutes: Option<i64>,
    missing_search_interval_hours: Option<i64>,
    metadata_refresh_interval_hours: Option<i64>,
    subtitle_search_interval_hours: Option<i64>,
    disk_scan_interval_hours: Option<i64>,
    requests_expire_interval_hours: Option<i64>,
    trash_sync_interval_hours: Option<i64>,
}

const FIELDS: [(&str, &str); 8] = [
    ("paused", PAUSED_KEY),
    ("rssSyncIntervalMinutes", crate::rss::RSS_SYNC_KEY),
    (
        "missingSearchIntervalHours",
        crate::missing_search::MISSING_SEARCH_KEY,
    ),
    (
        "metadataRefreshIntervalHours",
        crate::scheduler::METADATA_REFRESH_KEY,
    ),
    (
        "subtitleSearchIntervalHours",
        crate::scheduler::SUBTITLE_SEARCH_KEY,
    ),
    (
        "diskScanIntervalHours",
        crate::library::DISK_SCAN_INTERVAL_KEY,
    ),
    (
        "requestsExpireIntervalHours",
        crate::requests::EXPIRE_INTERVAL_KEY,
    ),
    (
        "trashSyncIntervalHours",
        crate::trash_guides::SYNC_INTERVAL_KEY,
    ),
];

const RANGES: [(i64, i64); 7] = [
    (1, MAX_RSS_MINUTES),
    (1, MAX_HOURS),
    (1, MAX_HOURS),
    (1, MAX_HOURS),
    (1, MAX_HOURS),
    (1, MAX_HOURS),
    (1, MAX_HOURS),
];

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "task settings");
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

/// The effective interval in units, matching `scheduler::Interval::resolve`:
/// an environment override that parses wins, then the table, then the default,
/// and the result is at least one.
async fn interval_units(state: &AppState, key: &str, default: i64) -> i64 {
    let value = if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse::<i64>().ok()
    } else {
        db::settings::get_i64(&state.db, key).await.ok().flatten()
    };
    value.unwrap_or(default).max(1)
}

async fn current(state: &AppState) -> Result<TaskSettings, Problem> {
    Ok(TaskSettings {
        paused: crate::automation::paused_checked(state).await?,
        rss_sync_interval_minutes: interval_units(
            state,
            crate::rss::RSS_SYNC_KEY,
            DEFAULT_RSS_SYNC_MINUTES,
        )
        .await,
        missing_search_interval_hours: interval_units(
            state,
            crate::missing_search::MISSING_SEARCH_KEY,
            DEFAULT_MISSING_SEARCH_HOURS,
        )
        .await,
        metadata_refresh_interval_hours: interval_units(
            state,
            crate::scheduler::METADATA_REFRESH_KEY,
            DEFAULT_METADATA_REFRESH_HOURS,
        )
        .await,
        subtitle_search_interval_hours: interval_units(
            state,
            crate::scheduler::SUBTITLE_SEARCH_KEY,
            DEFAULT_SUBTITLE_SEARCH_HOURS,
        )
        .await,
        disk_scan_interval_hours: interval_units(
            state,
            crate::library::DISK_SCAN_INTERVAL_KEY,
            DEFAULT_DISK_SCAN_HOURS,
        )
        .await,
        requests_expire_interval_hours: interval_units(
            state,
            crate::requests::EXPIRE_INTERVAL_KEY,
            DEFAULT_REQUESTS_EXPIRE_HOURS,
        )
        .await,
        trash_sync_interval_hours: interval_units(
            state,
            crate::trash_guides::SYNC_INTERVAL_KEY,
            DEFAULT_TRASH_SYNC_HOURS,
        )
        .await,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The automation and task settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/tasks",
    operation_id = "get_task_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = TaskSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<TaskSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the automation and task settings. A changed interval wakes the
/// running scheduler, so it applies from the next wait.
#[utoipa::path(
    put,
    path = "/api/v1/settings/tasks",
    operation_id = "update_task_settings",
    tag = "settings",
    request_body = TaskSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = TaskSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<TaskSettingsPatch>,
) -> Result<Json<TaskSettings>, Problem> {
    let sent = [
        body.rss_sync_interval_minutes,
        body.missing_search_interval_hours,
        body.metadata_refresh_interval_hours,
        body.subtitle_search_interval_hours,
        body.disk_scan_interval_hours,
        body.requests_expire_interval_hours,
        body.trash_sync_interval_hours,
    ];
    if body.paused.is_some() && state.settings_overrides.contains(PAUSED_KEY) {
        return Err(overridden(PAUSED_KEY));
    }
    for (((field, key), value), (low, high)) in FIELDS[1..].iter().zip(sent).zip(RANGES) {
        let Some(value) = value else { continue };
        if state.settings_overrides.contains(key) {
            return Err(overridden(key));
        }
        if !(low..=high).contains(&value) {
            return Err(Problem::validation(
                field,
                &format!("must be between {low} and {high}"),
            ));
        }
    }

    let before = current(&state).await?;
    if let Some(value) = body.paused {
        set_bool(&state.db, PAUSED_KEY, value)
            .await
            .map_err(internal)?;
    }
    for ((_, key), value) in FIELDS[1..].iter().zip(sent) {
        if let Some(value) = value {
            set_i64(&state.db, key, value).await.map_err(internal)?;
        }
    }
    if sent.iter().any(Option::is_some) {
        state.reschedule_tasks();
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field("paused", before.paused, after.paused)
        .field(
            "rssSyncIntervalMinutes",
            before.rss_sync_interval_minutes,
            after.rss_sync_interval_minutes,
        )
        .field(
            "missingSearchIntervalHours",
            before.missing_search_interval_hours,
            after.missing_search_interval_hours,
        )
        .field(
            "metadataRefreshIntervalHours",
            before.metadata_refresh_interval_hours,
            after.metadata_refresh_interval_hours,
        )
        .field(
            "subtitleSearchIntervalHours",
            before.subtitle_search_interval_hours,
            after.subtitle_search_interval_hours,
        )
        .field(
            "diskScanIntervalHours",
            before.disk_scan_interval_hours,
            after.disk_scan_interval_hours,
        )
        .field(
            "requestsExpireIntervalHours",
            before.requests_expire_interval_hours,
            after.requests_expire_interval_hours,
        )
        .field(
            "trashSyncIntervalHours",
            before.trash_sync_interval_hours,
            after.trash_sync_interval_hours,
        );
    let event = Event::new("setting.updated")
        .target("setting", "tasks")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
