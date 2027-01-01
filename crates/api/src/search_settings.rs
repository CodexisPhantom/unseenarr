//! Search settings (docs/10-configuration.md): minimum seeders, the missing
//! search run limit and the pause between searches.

use axum::Json;
use axum::extract::State;
use db::settings::{set_bool, set_i64};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::indexer_ranking::{RANKING_KEY, setting as ranking_setting};
use crate::missing_search::{
    DEFAULT_INDEXER_DELAY_MS, DEFAULT_MISSING_SEARCH_LIMIT, INDEXER_DELAY_KEY,
    MISSING_SEARCH_LIMIT_KEY,
};
use crate::releases::{DEFAULT_MINIMUM_SEEDERS, MINIMUM_SEEDERS_KEY};

const MAX_MINIMUM_SEEDERS: i64 = 1_000_000;
const MAX_RUN_LIMIT: i64 = 1_000_000;
const MAX_DELAY_MS: i64 = 3_600_000;

/// The search settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchSettings {
    /// Minimum reported seeders of a torrent. Zero turns the check off.
    minimum_seeders: i64,
    /// Wanted items searched in one missing-search run.
    missing_run_limit: i64,
    /// Pause between two searches of a missing-search run, in milliseconds.
    missing_search_delay_ms: i64,
    /// Rank indexers for automatic searches by past results (issue #740).
    rank_automatic_indexers: bool,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchSettingsPatch {
    minimum_seeders: Option<i64>,
    missing_run_limit: Option<i64>,
    missing_search_delay_ms: Option<i64>,
    rank_automatic_indexers: Option<bool>,
}

const FIELDS: [(&str, &str); 3] = [
    ("minimumSeeders", MINIMUM_SEEDERS_KEY),
    ("missingRunLimit", MISSING_SEARCH_LIMIT_KEY),
    ("missingSearchDelayMs", INDEXER_DELAY_KEY),
];

const RANKING_FIELD: &str = "rankAutomaticIndexers";

const RANGES: [(i64, i64); 3] = [
    (0, MAX_MINIMUM_SEEDERS),
    (0, MAX_RUN_LIMIT),
    (0, MAX_DELAY_MS),
];

async fn setting(state: &AppState, key: &str, default: i64) -> Result<i64, Problem> {
    if let Some(raw) = state.settings_overrides.get(key)
        && let Ok(value) = raw.expose().trim().parse::<i64>()
    {
        return Ok(value);
    }
    db::settings::get_i64(&state.db, key)
        .await
        .map_err(internal)
        .map(|stored| stored.unwrap_or(default))
}

async fn current(state: &AppState) -> Result<SearchSettings, Problem> {
    let mut overridden: Vec<&'static str> = FIELDS
        .iter()
        .filter(|(_, key)| state.settings_overrides.contains(key))
        .map(|(field, _)| *field)
        .collect();
    if state.settings_overrides.contains(RANKING_KEY) {
        overridden.push(RANKING_FIELD);
    }
    Ok(SearchSettings {
        minimum_seeders: setting(state, MINIMUM_SEEDERS_KEY, DEFAULT_MINIMUM_SEEDERS)
            .await?
            .clamp(0, i64::from(u32::MAX)),
        missing_run_limit: setting(
            state,
            MISSING_SEARCH_LIMIT_KEY,
            DEFAULT_MISSING_SEARCH_LIMIT,
        )
        .await?
        .max(0),
        missing_search_delay_ms: setting(state, INDEXER_DELAY_KEY, DEFAULT_INDEXER_DELAY_MS)
            .await?
            .max(0),
        rank_automatic_indexers: ranking_setting(state).await?,
        overridden,
    })
}

/// The search settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/search",
    operation_id = "get_search_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = SearchSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<SearchSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the search settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/search",
    operation_id = "update_search_settings",
    tag = "settings",
    request_body = SearchSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = SearchSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<SearchSettingsPatch>,
) -> Result<Json<SearchSettings>, Problem> {
    let sent = [
        body.minimum_seeders,
        body.missing_run_limit,
        body.missing_search_delay_ms,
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
    if body.rank_automatic_indexers.is_some() && state.settings_overrides.contains(RANKING_KEY) {
        return Err(Problem::setting_overridden(RANKING_KEY));
    }

    let before = current(&state).await?;
    if let Some(value) = body.minimum_seeders {
        set_i64(&state.db, MINIMUM_SEEDERS_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.missing_run_limit {
        set_i64(&state.db, MISSING_SEARCH_LIMIT_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.missing_search_delay_ms {
        set_i64(&state.db, INDEXER_DELAY_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.rank_automatic_indexers {
        set_bool(&state.db, RANKING_KEY, value)
            .await
            .map_err(internal)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field(
            "minimumSeeders",
            before.minimum_seeders,
            after.minimum_seeders,
        )
        .field(
            "missingRunLimit",
            before.missing_run_limit,
            after.missing_run_limit,
        )
        .field(
            "missingSearchDelayMs",
            before.missing_search_delay_ms,
            after.missing_search_delay_ms,
        )
        .field(
            "rankAutomaticIndexers",
            before.rank_automatic_indexers,
            after.rank_automatic_indexers,
        );
    let event = Event::new("setting.updated")
        .target("setting", "search")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "search settings");
    Problem::internal()
}
