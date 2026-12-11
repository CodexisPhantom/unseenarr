//! The TVDB key and provider order settings, and the client the routes build from.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use db::settings::{SecretSetting, get_secret, get_string, set_secret, set_string};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

pub const KEY: &str = "tvdb.api_key";
pub const ORDER_KEY: &str = "metadata.provider_order";
const DEFAULT_ORDER: [&str; 2] = ["tmdb", "tvdb"];

pub fn parse_provider_order(s: &str) -> Option<Vec<String>> {
    let order: Vec<String> = s
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    if order.len() != 2 {
        return None;
    }
    if order[0] == order[1] {
        return None;
    }
    if !(order.contains(&"tmdb".to_owned()) && order.contains(&"tvdb".to_owned())) {
        return None;
    }
    Some(order)
}

pub async fn provider_order(state: &AppState) -> Vec<String> {
    let raw = if let Some(value) = state.settings_overrides.get(ORDER_KEY) {
        Some(value.expose().to_owned())
    } else {
        get_string(&state.db, ORDER_KEY).await.unwrap_or(None)
    };
    raw.and_then(|raw| parse_provider_order(&raw))
        .unwrap_or_else(|| DEFAULT_ORDER.iter().map(|s| s.to_string()).collect())
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "tvdb settings");
    Problem::internal()
}

fn not_configured(detail: &str) -> Problem {
    let mut problem = Problem::new(
        StatusCode::CONFLICT,
        "tvdb_not_configured",
        "TVDB is not configured",
    );
    problem.detail = Some(detail.to_owned());
    problem
}

async fn stored_key(state: &AppState) -> Result<Option<SecretSetting>, Problem> {
    if let Some(key) = state.settings_overrides.get(KEY) {
        return Ok(Some(SecretSetting::Set(key.clone())));
    }
    get_secret(&state.db, &state.secrets, KEY)
        .await
        .map_err(failed)
}

/// The TVDB client built last, with the key and base URL it was built for.
/// The key is held only to tell a changed key apart; the client holds the
/// same value. Kept in `AppState` so the login token survives between
/// requests instead of a fresh `/login` round-trip per call.
pub(crate) struct CachedTvdbClient {
    key: db::secret::Secret,
    base_url: String,
    client: unseenarr_core::tvdb::TvdbClient,
}

pub async fn tvdb_client(state: &AppState) -> Result<unseenarr_core::tvdb::TvdbClient, Problem> {
    let key = match stored_key(state).await? {
        Some(SecretSetting::Set(key)) => key,
        Some(SecretSetting::MustReenter) => {
            return Err(not_configured(
                "The stored TVDB API key cannot be read. Enter it again in settings.",
            ));
        }
        None => {
            return Err(not_configured("Set the TVDB API key in Settings."));
        }
    };
    let base_url = state.tvdb_base_url.trim_end_matches('/');
    // No await under the lock: building a client is plain field copies.
    let mut cache = state.tvdb_cache.lock().unwrap();
    if let Some(cached) = cache.as_ref()
        && cached.key == key
        && cached.base_url == base_url
    {
        return Ok(cached.client.clone());
    }
    let client = unseenarr_core::tvdb::TvdbClient::new(state.http.clone(), base_url, key.expose());
    *cache = Some(CachedTvdbClient {
        key,
        base_url: base_url.to_owned(),
        client: client.clone(),
    });
    Ok(client)
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TvdbSettings {
    has_api_key: bool,
    api_key_must_be_reentered: bool,
    provider_order: Vec<String>,
    overridden: Vec<&'static str>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TvdbSettingsPatch {
    api_key: Option<String>,
    provider_order: Option<Vec<String>>,
}

async fn current(state: &AppState) -> Result<TvdbSettings, Problem> {
    let key = stored_key(state).await?;
    let overridden = [("apiKey", KEY), ("providerOrder", ORDER_KEY)]
        .into_iter()
        .filter(|(_, key)| state.settings_overrides.contains(key))
        .map(|(field, _)| field)
        .collect();
    Ok(TvdbSettings {
        has_api_key: matches!(key, Some(SecretSetting::Set(_))),
        api_key_must_be_reentered: matches!(key, Some(SecretSetting::MustReenter)),
        provider_order: provider_order(state).await,
        overridden,
    })
}

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "{key} is set by {} and cannot be changed here. Remove the variable to edit it.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

#[utoipa::path(
    get,
    path = "/api/v1/settings/tvdb",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = TvdbSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<TvdbSettings>, Problem> {
    current(&state).await.map(Json)
}

#[utoipa::path(
    put,
    path = "/api/v1/settings/tvdb",
    tag = "settings",
    request_body = TvdbSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = TvdbSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<TvdbSettingsPatch>,
) -> Result<Json<TvdbSettings>, Problem> {
    let api_key = body.api_key.map(|key| key.trim().to_owned());
    if api_key.as_ref().is_some_and(String::is_empty) {
        return Err(Problem::validation("apiKey", "must not be empty"));
    }
    let joined = body.provider_order.as_ref().map(|order| order.join(","));
    if let Some(joined) = &joined
        && parse_provider_order(joined).is_none()
    {
        return Err(Problem::validation(
            "providerOrder",
            "Provider order must list tmdb and tvdb exactly once.",
        ));
    }

    if api_key.is_some() && state.settings_overrides.contains(KEY) {
        return Err(overridden(KEY));
    }
    if joined.is_some() && state.settings_overrides.contains(ORDER_KEY) {
        return Err(overridden(ORDER_KEY));
    }

    let before = current(&state).await?;
    if let Some(key) = &api_key {
        set_secret(
            &state.db,
            &state.secrets,
            KEY,
            &db::secret::Secret::new(key.as_str()),
        )
        .await
        .map_err(failed)?;
    }
    if let Some(joined) = &joined {
        set_string(&state.db, ORDER_KEY, joined)
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await?;

    let mut changes = Changes::new().field(
        "providerOrder",
        before.provider_order.join(","),
        after.provider_order.join(","),
    );
    if api_key.is_some() {
        changes = changes.secret("apiKey");
    }
    let event = Event::new("setting.updated")
        .target("setting", "tvdb")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
