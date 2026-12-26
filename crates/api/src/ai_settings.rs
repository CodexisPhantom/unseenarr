//! AI limits and budgets (ADR 0015, docs/10-configuration.md). The daily
//! token cap is global; the turn limits and provider timeout apply to every
//! chat and rule turn. A zero daily cap is unlimited.

use axum::Json;
use axum::extract::State;
use db::settings::set_i64;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting key for the global daily token cap. Zero is unlimited.
pub const DAILY_TOKEN_CAP_KEY: &str = "ai.daily_token_cap";
/// Setting key for the provider call timeout, in seconds.
pub const PROVIDER_TIMEOUT_SECONDS_KEY: &str = "ai.provider_timeout_seconds";
/// Setting key for the tool iteration limit of one turn.
pub const MAX_TOOL_ITERATIONS_KEY: &str = "ai.max_tool_iterations";
/// Setting key for the tool call limit of one turn.
pub const MAX_TOOL_CALLS_PER_TURN_KEY: &str = "ai.max_tool_calls_per_turn";
/// Setting key for the token limit of one turn.
pub const MAX_TOKENS_PER_TURN_KEY: &str = "ai.max_tokens_per_turn";

/// Default global daily token cap.
pub const DEFAULT_DAILY_TOKEN_CAP: i64 = 1_000_000;
/// Largest global daily token cap.
pub const MAX_DAILY_TOKEN_CAP: i64 = 100_000_000;
/// Default timeout of one provider call, in seconds.
pub const DEFAULT_PROVIDER_TIMEOUT_SECONDS: i64 = 60;
/// Largest provider timeout, in seconds.
pub const MAX_PROVIDER_TIMEOUT_SECONDS: i64 = 300;
/// Default tool iteration limit of one turn.
pub const DEFAULT_MAX_TOOL_ITERATIONS: i64 = 8;
/// Largest tool iteration limit.
pub const MAX_TOOL_ITERATIONS_LIMIT: i64 = 32;
/// Default tool call limit of one turn.
pub const DEFAULT_MAX_TOOL_CALLS_PER_TURN: i64 = 16;
/// Largest tool call limit of one turn.
pub const MAX_TOOL_CALLS_PER_TURN_LIMIT: i64 = 64;
/// Default token limit of one turn.
pub const DEFAULT_MAX_TOKENS_PER_TURN: i64 = 100_000;
/// Largest token limit of one turn.
pub const MAX_TOKENS_PER_TURN_LIMIT: i64 = 10_000_000;

const FIELDS: [(&str, &str); 5] = [
    ("dailyTokenCap", DAILY_TOKEN_CAP_KEY),
    ("providerTimeoutSeconds", PROVIDER_TIMEOUT_SECONDS_KEY),
    ("maxToolIterations", MAX_TOOL_ITERATIONS_KEY),
    ("maxToolCallsPerTurn", MAX_TOOL_CALLS_PER_TURN_KEY),
    ("maxTokensPerTurn", MAX_TOKENS_PER_TURN_KEY),
];

/// The AI budget and turn settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    /// Daily tokens across all AI turns. Zero is unlimited.
    daily_token_cap: i64,
    /// Seconds one provider call may take.
    provider_timeout_seconds: i64,
    /// Most tool iterations in one turn.
    max_tool_iterations: i64,
    /// Most tool calls in one turn.
    max_tool_calls_per_turn: i64,
    /// Most tokens in one turn.
    max_tokens_per_turn: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiSettingsPatch {
    daily_token_cap: Option<i64>,
    provider_timeout_seconds: Option<i64>,
    max_tool_iterations: Option<i64>,
    max_tool_calls_per_turn: Option<i64>,
    max_tokens_per_turn: Option<i64>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "AI settings");
    Problem::internal()
}

fn range(key: &str) -> (i64, i64) {
    match key {
        DAILY_TOKEN_CAP_KEY => (0, MAX_DAILY_TOKEN_CAP),
        PROVIDER_TIMEOUT_SECONDS_KEY => (1, MAX_PROVIDER_TIMEOUT_SECONDS),
        MAX_TOOL_ITERATIONS_KEY => (1, MAX_TOOL_ITERATIONS_LIMIT),
        MAX_TOOL_CALLS_PER_TURN_KEY => (1, MAX_TOOL_CALLS_PER_TURN_LIMIT),
        MAX_TOKENS_PER_TURN_KEY => (1, MAX_TOKENS_PER_TURN_LIMIT),
        _ => (i64::MIN, i64::MAX),
    }
}

fn default_for(key: &str) -> i64 {
    match key {
        DAILY_TOKEN_CAP_KEY => DEFAULT_DAILY_TOKEN_CAP,
        PROVIDER_TIMEOUT_SECONDS_KEY => DEFAULT_PROVIDER_TIMEOUT_SECONDS,
        MAX_TOOL_ITERATIONS_KEY => DEFAULT_MAX_TOOL_ITERATIONS,
        MAX_TOOL_CALLS_PER_TURN_KEY => DEFAULT_MAX_TOOL_CALLS_PER_TURN,
        MAX_TOKENS_PER_TURN_KEY => DEFAULT_MAX_TOKENS_PER_TURN,
        _ => 0,
    }
}

async fn resolve(state: &AppState, key: &str) -> Result<i64, Problem> {
    let (low, high) = range(key);
    if let Some(raw) = state.settings_overrides.get(key) {
        return Ok(raw
            .expose()
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|value| (low..=high).contains(value))
            .unwrap_or_else(|| default_for(key)));
    }
    let stored = db::settings::get_i64(&state.db, key)
        .await
        .map_err(failed)?;
    Ok(stored
        .filter(|value| (low..=high).contains(value))
        .unwrap_or_else(|| default_for(key)))
}

async fn current(state: &AppState) -> Result<AiSettings, Problem> {
    Ok(AiSettings {
        daily_token_cap: resolve(state, DAILY_TOKEN_CAP_KEY).await?,
        provider_timeout_seconds: resolve(state, PROVIDER_TIMEOUT_SECONDS_KEY).await?,
        max_tool_iterations: resolve(state, MAX_TOOL_ITERATIONS_KEY).await?,
        max_tool_calls_per_turn: resolve(state, MAX_TOOL_CALLS_PER_TURN_KEY).await?,
        max_tokens_per_turn: resolve(state, MAX_TOKENS_PER_TURN_KEY).await?,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The global daily token cap. Zero means unlimited.
pub(crate) async fn daily_token_cap(state: &AppState) -> Result<u64, Problem> {
    Ok(u64::try_from(resolve(state, DAILY_TOKEN_CAP_KEY).await?).unwrap_or(0))
}

/// The per-turn limits and provider timeout in force.
pub(crate) async fn turn_limits(state: &AppState) -> Result<ai::TurnLimits, Problem> {
    let iterations = resolve(state, MAX_TOOL_ITERATIONS_KEY).await?;
    let calls = resolve(state, MAX_TOOL_CALLS_PER_TURN_KEY).await?;
    let tokens = resolve(state, MAX_TOKENS_PER_TURN_KEY).await?;
    let timeout = resolve(state, PROVIDER_TIMEOUT_SECONDS_KEY).await?;
    Ok(ai::TurnLimits {
        max_tool_iterations: usize::try_from(iterations).unwrap_or(ai::MAX_TOOL_ITERATIONS),
        max_tool_calls: usize::try_from(calls).unwrap_or(ai::MAX_TOOL_CALLS_PER_TURN),
        max_tokens: u64::try_from(tokens).unwrap_or(ai::MAX_TOKENS_PER_TURN),
        provider_timeout: std::time::Duration::from_secs(u64::try_from(timeout).unwrap_or(60)),
    })
}

/// The AI budget and turn settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/ai",
    operation_id = "get_ai_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = AiSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<AiSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the AI budget and turn settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/ai",
    operation_id = "update_ai_settings",
    tag = "settings",
    request_body = AiSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = AiSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<AiSettingsPatch>,
) -> Result<Json<AiSettings>, Problem> {
    let sent = [
        body.daily_token_cap,
        body.provider_timeout_seconds,
        body.max_tool_iterations,
        body.max_tool_calls_per_turn,
        body.max_tokens_per_turn,
    ];
    for (((field, key), value), (low, high)) in FIELDS
        .iter()
        .zip(sent)
        .zip(FIELDS.iter().map(|(_, key)| range(key)))
    {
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
    for ((_, key), value) in FIELDS.iter().zip(sent) {
        if let Some(value) = value {
            set_i64(&state.db, key, value).await.map_err(failed)?;
        }
    }
    let after = current(&state).await?;
    let changes = Changes::new()
        .field(
            "dailyTokenCap",
            before.daily_token_cap,
            after.daily_token_cap,
        )
        .field(
            "providerTimeoutSeconds",
            before.provider_timeout_seconds,
            after.provider_timeout_seconds,
        )
        .field(
            "maxToolIterations",
            before.max_tool_iterations,
            after.max_tool_iterations,
        )
        .field(
            "maxToolCallsPerTurn",
            before.max_tool_calls_per_turn,
            after.max_tool_calls_per_turn,
        )
        .field(
            "maxTokensPerTurn",
            before.max_tokens_per_turn,
            after.max_tokens_per_turn,
        );
    let event = Event::new("setting.updated")
        .target("setting", "ai")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::testing::temp_db;

    #[tokio::test]
    async fn defaults_and_invalid_stored_values_fall_back() {
        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let settings = current(&state).await.unwrap();
        assert_eq!(settings.daily_token_cap, DEFAULT_DAILY_TOKEN_CAP);
        assert_eq!(
            settings.provider_timeout_seconds,
            DEFAULT_PROVIDER_TIMEOUT_SECONDS
        );
        assert_eq!(settings.max_tool_iterations, DEFAULT_MAX_TOOL_ITERATIONS);
        assert_eq!(
            settings.max_tool_calls_per_turn,
            DEFAULT_MAX_TOOL_CALLS_PER_TURN
        );
        assert_eq!(settings.max_tokens_per_turn, DEFAULT_MAX_TOKENS_PER_TURN);
        db::settings::set_i64(&state.db, DAILY_TOKEN_CAP_KEY, -1)
            .await
            .unwrap();
        db::settings::set_i64(&state.db, MAX_TOKENS_PER_TURN_KEY, 0)
            .await
            .unwrap();
        let settings = current(&state).await.unwrap();
        assert_eq!(settings.daily_token_cap, DEFAULT_DAILY_TOKEN_CAP);
        assert_eq!(settings.max_tokens_per_turn, DEFAULT_MAX_TOKENS_PER_TURN);
    }
}
