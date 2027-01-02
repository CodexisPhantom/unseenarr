//! Indexer sync to Sonarr, Radarr, Lidarr, Readarr, Whisparr, Mylar3 and
//! LazyLibrarian (issues #733 and #734, docs/14-compatibility.md). The sync
//! writes only the indexer endpoints of the apps, and only feeds it created or
//! the user took over after a preview.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::convert::Infallible;

use arr_compat::book_sync::{BookIndexer, BookIndexerClient, ProviderType};
use arr_compat::sync::{AppKind, IndexerSyncClient, RemoteIndexer, SyncError, category_value};
use axum::Json;
use axum::extract::{FromRequestParts, Path as UrlPath, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use db::entities::indexer_app_links;
use db::indexer_apps::{self as store, App};
use db::indexers::Indexer as LocalIndexer;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use unseenarr_core::http::check_url_text;
use unseenarr_core::indexer;
use unseenarr_core::permission::Permission;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, IndexersManage, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// The scheduled task name.
pub const TASK_NAME: &str = "indexer_sync.sync";
/// Fixed interval between scheduled sync runs.
pub const INTERVAL_SECONDS: u64 = 3600;

/// Settings keys of the sync profile.
pub const ENABLE_RSS_KEY: &str = "indexer_sync.enable_rss";
pub const ENABLE_AUTOMATIC_KEY: &str = "indexer_sync.enable_automatic_search";
pub const ENABLE_INTERACTIVE_KEY: &str = "indexer_sync.enable_interactive_search";
pub const MINIMUM_SEEDERS_KEY: &str = "indexer_sync.minimum_seeders";
const PUBLIC_URL_KEY: &str = "indexer_sync.public_url";
const MAX_MINIMUM_SEEDERS: i64 = 1_000_000;

const FIELDS: [(&str, &str); 4] = [
    ("enableRss", ENABLE_RSS_KEY),
    ("enableAutomaticSearch", ENABLE_AUTOMATIC_KEY),
    ("enableInteractiveSearch", ENABLE_INTERACTIVE_KEY),
    ("minimumSeeders", MINIMUM_SEEDERS_KEY),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "indexer sync");
    Problem::internal()
}

fn app_error(error: impl std::fmt::Display) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "indexer_app_failed",
        "The app did not answer",
    );
    problem.detail = Some(error.to_string());
    problem
}

fn key_unreadable(which: &str) -> Problem {
    Problem::conflict(
        "indexer_app_key_unreadable",
        &format!("The stored {which} cannot be read; enter it again"),
    )
}

/// One app entry as the API returns it. Neither key is ever returned.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerApp {
    id: i32,
    kind: String,
    name: String,
    url: String,
    has_api_key: bool,
    api_key_must_be_reentered: bool,
    feed_key_must_be_reentered: bool,
    categories: Vec<i32>,
    tags: Vec<i32>,
    sync_level: String,
    last_sync_at: Option<String>,
    last_sync_status: Option<String>,
    last_sync_error: Option<String>,
    created_at: String,
}

fn response(state: &AppState, app: App) -> Result<IndexerApp, Problem> {
    let model = app.model;
    let readable = db::secret::decrypt(&state.secrets, &model.api_key).is_ok();
    let feed_readable = db::secret::decrypt(&state.secrets, &model.feed_api_key).is_ok();
    let categories: Vec<i32> = serde_json::from_value(model.categories).map_err(failed)?;
    Ok(IndexerApp {
        id: model.id,
        kind: model.kind,
        name: model.name,
        url: model.url,
        has_api_key: readable,
        api_key_must_be_reentered: !readable,
        feed_key_must_be_reentered: !feed_readable,
        categories,
        tags: app.tags,
        sync_level: model.sync_level,
        last_sync_at: model.last_sync_at,
        last_sync_status: model.last_sync_status,
        last_sync_error: model.last_sync_error,
        created_at: model.created_at,
    })
}

async fn load(state: &AppState, id: i32) -> Result<App, Problem> {
    store::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

fn store_error(error: store::AppError) -> Problem {
    match error {
        store::AppError::NotFound => Problem::not_found(),
        store::AppError::NameTaken => {
            Problem::conflict("indexer_app_name_taken", "Another app has this name")
        }
        store::AppError::UnknownTag => Problem::validation("tags", "must be ids of existing tags"),
        store::AppError::Db(error) => failed(error),
    }
}

/// What a caller sends to add an app entry. No `Debug`: it holds a key.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewIndexerApp {
    /// `radarr`, `sonarr`, `lidarr`, `readarr`, `whisparr`, `mylar3` or
    /// `lazylibrarian`.
    kind: String,
    name: String,
    /// Base URL of the app, such as `http://radarr:7878`.
    url: String,
    /// The app's API key. It is stored encrypted and never returned.
    #[schema(format = Password)]
    api_key: String,
    /// Category ids to send to this app. Absent or empty uses no category
    /// filter, except that a new app starts with its kind's defaults.
    #[serde(default)]
    categories: Option<Vec<i32>>,
    /// Local indexer tag ids to sync. Empty syncs every enabled indexer.
    #[serde(default)]
    tags: Vec<i32>,
    /// `off`, `add_remove` or `full`. Defaults to `off`.
    #[serde(default)]
    sync_level: Option<String>,
}

/// Changes an app entry. An absent field keeps the stored value; the kind
/// stays. A different URL needs `apiKey`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerAppPatch {
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    url: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, format = Password, nullable = false)]
    api_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<i32>>, nullable = false)]
    categories: Option<Option<Vec<i32>>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<i32>>, nullable = false)]
    tags: Option<Option<Vec<i32>>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    sync_level: Option<Option<String>>,
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn patch_value<T>(field: &str, value: Option<Option<T>>) -> Result<Option<T>, Problem> {
    match value {
        None => Ok(None),
        Some(None) => Err(Problem::validation(field, "must not be null")),
        Some(Some(value)) => Ok(Some(value)),
    }
}

fn validate_kind(kind: &str) -> Result<AppKind, Problem> {
    AppKind::parse(kind.trim()).ok_or_else(|| {
        Problem::validation(
            "kind",
            "must be `radarr`, `sonarr`, `lidarr`, `readarr`, `whisparr`, `mylar3` or `lazylibrarian`",
        )
    })
}

fn same_instance(left: &str, right: &str) -> bool {
    let normalize = |value: &str| -> Option<(String, String, Option<u16>, String)> {
        let url = url::Url::parse(value.trim()).ok()?;
        let path = url.path().trim_end_matches('/');
        let lower = path.to_ascii_lowercase();
        let prefix = lower
            .strip_suffix("/api/v3")
            .or_else(|| lower.strip_suffix("/api/v1"))
            .or_else(|| lower.strip_suffix("/api"));
        let path = match prefix {
            Some(stripped) => path[..stripped.len()].to_owned(),
            None => path.to_owned(),
        };
        Some((
            url.scheme().to_ascii_lowercase(),
            url.host_str()?.to_ascii_lowercase(),
            url.port_or_known_default(),
            path,
        ))
    };
    match (normalize(left), normalize(right)) {
        (Some(a), Some(b)) => a == b,
        _ => left.trim().trim_end_matches('/') == right.trim().trim_end_matches('/'),
    }
}

fn validate_url(url: &str) -> Result<(), Problem> {
    if url.trim().is_empty() {
        return Err(Problem::validation("url", "must not be blank"));
    }
    check_url_text(url.trim()).map_err(|error| Problem::validation("url", &error.to_string()))
}

fn validate_categories(categories: &[i32]) -> Result<(), Problem> {
    if categories.iter().any(|id| *id < 0) {
        return Err(Problem::validation("categories", "must not be negative"));
    }
    Ok(())
}

fn validate_sync_level(level: &str) -> Result<String, Problem> {
    match level {
        store::SYNC_OFF | store::SYNC_ADD_REMOVE | store::SYNC_FULL => Ok(level.to_owned()),
        _ => Err(Problem::validation(
            "syncLevel",
            "must be `off`, `add_remove` or `full`",
        )),
    }
}

async fn check_tags(state: &AppState, tags: &[i32]) -> Result<(), Problem> {
    for id in tags {
        if db::tags::find(&state.db, *id)
            .await
            .map_err(failed)?
            .is_none()
        {
            return Err(Problem::validation("tags", "must be ids of existing tags"));
        }
    }
    Ok(())
}

fn encrypt(app_state: &AppState, key: &str, field: &str) -> Result<String, Problem> {
    let key = key.trim();
    if key.is_empty() {
        return Err(Problem::validation(field, "must not be empty"));
    }
    Ok(db::secret::encrypt(
        &app_state.secrets,
        &db::secret::Secret::new(key),
    ))
}

/// Creates a dedicated API key for the app's feed requests: `search:run` and
/// `release:grab` for the feeds, owned by an enabled Owner so the key keeps
/// working when the caller only holds `indexers:manage`.
async fn create_feed_key(
    state: &AppState,
    caller: &Caller,
    name: &str,
) -> Result<(String, i32), Problem> {
    let owners = db::users::enabled_owners(&state.db).await.map_err(failed)?;
    let owner = match owners.first() {
        Some(owner) => owner.clone(),
        None if caller.has(Permission::SearchRun) && caller.has(Permission::ReleaseGrab) => {
            caller.user_id().to_owned()
        }
        None => {
            return Err(Problem::conflict(
                "indexer_app_no_key_owner",
                "No enabled Owner can own the feed API key",
            ));
        }
    };
    let key = crate::auth::hex(&rand::random::<[u8; 16]>());
    let permissions: BTreeSet<String> = ["search:run", "release:grab"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let created = db::api_keys::create(
        &state.db,
        &owner,
        &format!("Indexer sync: {name}"),
        &crate::api_keys::hash(&key),
        &key[..8],
        &permissions,
    )
    .await
    .map_err(failed)?;
    let encrypted = db::secret::encrypt(&state.secrets, &db::secret::Secret::new(key));
    Ok((encrypted, created.id))
}

/// The public base URL derived from a request: `UNSEENARR_BASE_URL` when
/// configured, the request otherwise. It shares the trusted proxy and
/// `X-Forwarded-Proto` rules of the per-indexer feeds.
pub struct RequestBase(String);

impl FromRequestParts<AppState> for RequestBase {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let base = crate::prowlarr_feed::base_url(state, parts);
        Ok(Self(base.trim_end_matches('/').to_owned()))
    }
}

async fn remember_base(state: &AppState, base: &str) -> Result<(), Problem> {
    if db::settings::get_string(&state.db, PUBLIC_URL_KEY)
        .await
        .map_err(failed)?
        .as_deref()
        != Some(base)
    {
        db::settings::set_string(&state.db, PUBLIC_URL_KEY, base)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// The base URL the scheduled task uses: `UNSEENARR_BASE_URL` when set, else
/// the URL a manual sync last saw.
async fn scheduled_base(state: &AppState) -> Result<String, String> {
    if let Some(origin) = &state.base_origin {
        return Ok(format!("{origin}{}", state.base_path)
            .trim_end_matches('/')
            .to_owned());
    }
    match db::settings::get_string(&state.db, PUBLIC_URL_KEY).await {
        Ok(Some(base)) if !base.trim().is_empty() => Ok(base),
        Ok(_) => Err(
            "The public base URL is unknown. Set UNSEENARR_BASE_URL or run a sync from the UI."
                .to_owned(),
        ),
        Err(error) => Err(format!("Cannot read the public base URL: {error}")),
    }
}

/// Lists the app entries.
#[utoipa::path(
    get,
    path = "/api/v1/indexer-apps",
    tag = "indexer-sync",
    responses(
        (status = 200, description = "The app entries", body = Vec<IndexerApp>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_apps(
    _: Require<IndexersManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IndexerApp>>, Problem> {
    let apps = store::list(&state.db).await.map_err(failed)?;
    apps.into_iter()
        .map(|app| response(&state, app))
        .collect::<Result<_, _>>()
        .map(Json)
}

/// Adds an app entry and creates the feed API key it uses.
#[utoipa::path(
    post,
    path = "/api/v1/indexer-apps",
    tag = "indexer-sync",
    request_body = NewIndexerApp,
    responses(
        (status = 201, description = "The new app entry", body = IndexerApp),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "Another app has this name", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
    )
)]
pub async fn create_app(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewIndexerApp>,
) -> Result<(StatusCode, Json<IndexerApp>), Problem> {
    let kind = validate_kind(&body.kind)?;
    let name = body.name.trim().to_owned();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be blank"));
    }
    let url = body.url.trim().to_owned();
    validate_url(&url)?;
    let categories = body
        .categories
        .unwrap_or_else(|| kind.default_categories().to_vec());
    validate_categories(&categories)?;
    check_tags(&state, &body.tags).await?;
    let sync_level = validate_sync_level(body.sync_level.as_deref().unwrap_or(store::SYNC_OFF))?;
    let api_key = encrypt(&state, &body.api_key, "apiKey")?;
    let (feed_api_key, feed_api_key_id) = create_feed_key(&state, &caller, &name).await?;
    let values = store::Values {
        kind: kind.as_str().to_owned(),
        name,
        url,
        api_key,
        categories,
        sync_level,
        feed_api_key,
        feed_api_key_id: Some(feed_api_key_id),
        tags: body.tags,
    };
    let row = match store::create(&state.db, values).await {
        Ok(row) => row,
        Err(error) => {
            if let Err(revoke_error) = db::api_keys::revoke(&state.db, feed_api_key_id).await {
                tracing::warn!(%revoke_error, "revoke orphaned indexer sync key");
            }
            return Err(store_error(error));
        }
    };
    let event = Event::new("indexer_app.created")
        .target("indexer_app", row.model.id)
        .data(json!({ "name": &row.model.name, "kind": &row.model.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(&state, row)?)))
}

/// Changes an app entry. It keeps its id, kind and feed key.
#[utoipa::path(
    patch,
    path = "/api/v1/indexer-apps/{id}",
    tag = "indexer-sync",
    params(("id" = i32, Path, description = "App entry id")),
    request_body = IndexerAppPatch,
    responses(
        (status = 200, description = "The changed app entry", body = IndexerApp),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such app entry", body = Problem),
        (status = 409, description = "Another app has this name", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
    )
)]
pub async fn update_app(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<IndexerAppPatch>,
) -> Result<Json<IndexerApp>, Problem> {
    let name = patch_value("name", body.name)?;
    let url = patch_value("url", body.url)?;
    let api_key = patch_value("apiKey", body.api_key)?;
    let categories = patch_value("categories", body.categories)?;
    let tags = patch_value("tags", body.tags)?;
    let sync_level = patch_value("syncLevel", body.sync_level)?;
    let _guard = state.indexer_sync_lock.lock().await;
    let current = load(&state, id).await?;
    let new_api_key = api_key
        .as_deref()
        .map(|key| encrypt(&state, key, "apiKey"))
        .transpose()?;
    let name = name.unwrap_or_else(|| current.model.name.clone());
    if name.trim().is_empty() {
        return Err(Problem::validation("name", "must not be blank"));
    }
    let url = url.unwrap_or_else(|| current.model.url.clone());
    validate_url(&url)?;
    let url_changed = url.trim() != current.model.url.trim();
    let instance_changed = !same_instance(&current.model.url, &url);
    if url_changed && api_key.is_none() {
        return Err(Problem::validation(
            "apiKey",
            "must be given when the URL changes",
        ));
    }
    let categories = match categories {
        Some(categories) => {
            validate_categories(&categories)?;
            categories
        }
        None => serde_json::from_value(current.model.categories.clone()).map_err(failed)?,
    };
    let tags = tags.unwrap_or_else(|| current.tags.clone());
    check_tags(&state, &tags).await?;
    let sync_level = match sync_level {
        Some(level) => validate_sync_level(&level)?,
        None => current.model.sync_level.clone(),
    };
    let values = store::Values {
        kind: current.model.kind.clone(),
        name: name.trim().to_owned(),
        url: url.trim().to_owned(),
        api_key: new_api_key.unwrap_or_else(|| current.model.api_key.clone()),
        categories,
        sync_level,
        feed_api_key: current.model.feed_api_key.clone(),
        feed_api_key_id: current.model.feed_api_key_id,
        tags,
    };
    let updated = if instance_changed {
        store::update_and_clear_links(&state.db, id, values).await
    } else {
        store::update(&state.db, id, values).await
    }
    .map_err(store_error)?;
    let before = response(&state, current)?;
    let after = response(&state, updated)?;
    let mut changes = Changes::new()
        .field("name", &before.name, &after.name)
        .field("categories", &before.categories, &after.categories)
        .field("tags", &before.tags, &after.tags)
        .field("syncLevel", &before.sync_level, &after.sync_level);
    if before.url != after.url {
        changes = changes.secret("url");
    }
    if api_key.is_some() {
        changes = changes.secret("apiKey");
    }
    let event = Event::new("indexer_app.updated")
        .target("indexer_app", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes an app entry, its links and the feed API key it generated. The
/// feeds in the app stay where they are.
#[utoipa::path(
    delete,
    path = "/api/v1/indexer-apps/{id}",
    tag = "indexer-sync",
    params(("id" = i32, Path, description = "App entry id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such app entry", body = Problem),
    )
)]
pub async fn delete_app(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
) -> Result<StatusCode, Problem> {
    let _guard = state.indexer_sync_lock.lock().await;
    let app = load(&state, id).await?;
    store::delete_and_revoke(&state.db, id, app.model.feed_api_key_id)
        .await
        .map_err(store_error)?;
    let event = Event::new("indexer_app.deleted")
        .target("indexer_app", id)
        .data(json!({ "name": &app.model.name, "kind": &app.model.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The sync profile: the search switches and minimum seeders every synced
/// feed gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncProfile {
    enable_rss: bool,
    enable_automatic_search: bool,
    enable_interactive_search: bool,
    /// Null leaves the field of an existing feed alone.
    minimum_seeders: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerSyncSettings {
    enable_rss: bool,
    enable_automatic_search: bool,
    enable_interactive_search: bool,
    minimum_seeders: Option<i32>,
    overridden: Vec<&'static str>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerSyncSettingsPatch {
    enable_rss: Option<bool>,
    enable_automatic_search: Option<bool>,
    enable_interactive_search: Option<bool>,
    /// Absent keeps the stored value; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    minimum_seeders: Option<Option<i32>>,
}

async fn bool_setting(state: &AppState, key: &str, default: bool) -> Result<bool, Problem> {
    if let Some(raw) = state.settings_overrides.get(key) {
        return Ok(raw.expose().trim().parse::<bool>().unwrap_or(default));
    }
    db::settings::get_bool(&state.db, key)
        .await
        .map_err(failed)
        .map(|value| value.unwrap_or(default))
}

async fn minimum_seeders_setting(state: &AppState) -> Result<Option<i32>, Problem> {
    if let Some(raw) = state.settings_overrides.get(MINIMUM_SEEDERS_KEY) {
        return Ok(raw
            .expose()
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| (0..=MAX_MINIMUM_SEEDERS as i32).contains(value)));
    }
    let value = db::settings::get_i64(&state.db, MINIMUM_SEEDERS_KEY)
        .await
        .map_err(failed)?;
    Ok(value.and_then(|value| i32::try_from(value).ok()))
}

async fn load_profile(state: &AppState) -> Result<SyncProfile, Problem> {
    Ok(SyncProfile {
        enable_rss: bool_setting(state, ENABLE_RSS_KEY, true).await?,
        enable_automatic_search: bool_setting(state, ENABLE_AUTOMATIC_KEY, true).await?,
        enable_interactive_search: bool_setting(state, ENABLE_INTERACTIVE_KEY, true).await?,
        minimum_seeders: minimum_seeders_setting(state).await?,
    })
}

async fn current_settings(state: &AppState) -> Result<IndexerSyncSettings, Problem> {
    let profile = load_profile(state).await?;
    Ok(IndexerSyncSettings {
        enable_rss: profile.enable_rss,
        enable_automatic_search: profile.enable_automatic_search,
        enable_interactive_search: profile.enable_interactive_search,
        minimum_seeders: profile.minimum_seeders,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The sync profile settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/indexer-sync",
    operation_id = "get_indexer_sync_settings",
    tag = "indexer-sync",
    responses(
        (status = 200, description = "The settings", body = IndexerSyncSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<IndexersManage>,
    State(state): State<AppState>,
) -> Result<Json<IndexerSyncSettings>, Problem> {
    current_settings(&state).await.map(Json)
}

/// Changes the sync profile settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/indexer-sync",
    operation_id = "update_indexer_sync_settings",
    tag = "indexer-sync",
    request_body = IndexerSyncSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = IndexerSyncSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<IndexerSyncSettingsPatch>,
) -> Result<Json<IndexerSyncSettings>, Problem> {
    let sent = [
        (body.enable_rss.is_some(), ENABLE_RSS_KEY),
        (body.enable_automatic_search.is_some(), ENABLE_AUTOMATIC_KEY),
        (
            body.enable_interactive_search.is_some(),
            ENABLE_INTERACTIVE_KEY,
        ),
        (body.minimum_seeders.is_some(), MINIMUM_SEEDERS_KEY),
    ];
    for (is_sent, key) in sent {
        if is_sent && state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
    }
    if let Some(Some(value)) = body.minimum_seeders
        && !(0..=MAX_MINIMUM_SEEDERS as i32).contains(&value)
    {
        return Err(Problem::validation(
            "minimumSeeders",
            &format!("must be between 0 and {MAX_MINIMUM_SEEDERS}"),
        ));
    }
    let before = current_settings(&state).await?;
    let db = &state.db;
    if let Some(value) = body.enable_rss {
        db::settings::set_bool(db, ENABLE_RSS_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.enable_automatic_search {
        db::settings::set_bool(db, ENABLE_AUTOMATIC_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.enable_interactive_search {
        db::settings::set_bool(db, ENABLE_INTERACTIVE_KEY, value)
            .await
            .map_err(failed)?;
    }
    match body.minimum_seeders {
        Some(Some(value)) => {
            db::settings::set_i64(db, MINIMUM_SEEDERS_KEY, i64::from(value))
                .await
                .map_err(failed)?;
        }
        Some(None) => {
            db::settings::remove(db, MINIMUM_SEEDERS_KEY)
                .await
                .map_err(failed)?;
        }
        None => {}
    }
    let after = current_settings(&state).await?;
    let changes = Changes::new()
        .field("enableRss", before.enable_rss, after.enable_rss)
        .field(
            "enableAutomaticSearch",
            before.enable_automatic_search,
            after.enable_automatic_search,
        )
        .field(
            "enableInteractiveSearch",
            before.enable_interactive_search,
            after.enable_interactive_search,
        )
        .field(
            "minimumSeeders",
            before.minimum_seeders,
            after.minimum_seeders,
        );
    let event = Event::new("indexer_sync_settings.updated")
        .target("setting", "indexer_sync")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// What one sync run changed in one app.
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    app_id: i32,
    app_name: String,
    kind: String,
    created: u32,
    updated: u32,
    removed: u32,
    unchanged: u32,
    skipped: u32,
    notes: Vec<String>,
}

/// One app in a bulk sync answer, including a failure that did not stop the
/// other apps.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncOutcome {
    app_id: i32,
    app_name: String,
    ok: bool,
    error: Option<String>,
    report: Option<SyncReport>,
}

/// The result of syncing every app entry.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkSyncReport {
    apps: Vec<AppSyncOutcome>,
}

/// A feed in the app that Prowlarr created and Unseenarr can take over.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverCandidate {
    app_indexer_id: i32,
    /// The provider type and name for apps without numeric provider ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    app_indexer_key: Option<String>,
    name: String,
    implementation: String,
    protocol: String,
    base_url: Option<String>,
    local_indexer_id: Option<i32>,
    local_indexer_name: Option<String>,
    can_take_over: bool,
}

/// The preview of Prowlarr-created feeds in one app. Nothing is changed.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverPreview {
    candidates: Vec<TakeoverCandidate>,
    notes: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverRequest {
    /// The app indexer ids to take over, from the preview.
    #[serde(default)]
    app_indexer_ids: Option<Vec<i32>>,
    /// The provider keys to take over for Mylar3 and LazyLibrarian, from the
    /// preview.
    #[serde(default)]
    app_indexer_keys: Option<Vec<String>>,
}

/// What a takeover changed.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverReport {
    taken_over: u32,
    names: Vec<String>,
    notes: Vec<String>,
    /// Feeds that could not be taken over.
    errors: Vec<String>,
}

/// The local indexer fields that become a feed in an app.
struct DesiredFeed<'a> {
    local: &'a LocalIndexer,
    categories: Vec<i32>,
    anime_categories: Vec<i32>,
}

/// The local indexer is enabled, matches the app's tags and has at least one
/// category the app accepts.
fn desired_feed<'a>(
    local: &'a LocalIndexer,
    app: &App,
    app_categories: &[i32],
) -> Option<DesiredFeed<'a>> {
    if !local.model.enabled {
        return None;
    }
    if !app.tags.is_empty() && !local.tags.iter().any(|tag| app.tags.contains(tag)) {
        return None;
    }
    let movie: Vec<i32> =
        serde_json::from_value(local.model.categories.clone()).unwrap_or_default();
    let tv: Vec<i32> =
        serde_json::from_value(local.model.tv_categories.clone()).unwrap_or_default();
    let mut combined: Vec<i32> = movie.iter().chain(tv.iter()).copied().collect();
    combined.sort_unstable();
    combined.dedup();
    let relevant: Vec<i32> = if app_categories.is_empty() {
        combined
    } else {
        combined
            .into_iter()
            .filter(|id| app_categories.contains(id))
            .collect()
    };
    if relevant.is_empty() {
        return None;
    }
    let (categories, anime_categories) = match AppKind::parse(&app.model.kind) {
        Some(AppKind::Sonarr) => {
            let tv: Vec<i32> = relevant
                .into_iter()
                .filter(|id| (5000..6000).contains(id))
                .collect();
            if tv.is_empty() {
                return None;
            }
            let anime = if tv.contains(&5070) {
                vec![5070]
            } else {
                Vec::new()
            };
            let categories = tv.into_iter().filter(|id| *id != 5070).collect();
            (categories, anime)
        }
        _ => (relevant, Vec::new()),
    };
    Some(DesiredFeed {
        local,
        categories,
        anime_categories,
    })
}

fn implementation_for(local: &LocalIndexer) -> (&'static str, &'static str) {
    match local.model.kind.as_str() {
        indexer::NEWZNAB => ("Newznab", "usenet"),
        // Cardigann definitions are served through the same Torznab feed.
        _ => ("Torznab", "torrent"),
    }
}

/// Applies the fields Unseenarr manages to `resource`. Every other field,
/// the priority, tags, download client and unknown keys stay as they were.
fn apply_managed(
    resource: &mut RemoteIndexer,
    kind: AppKind,
    feed: &DesiredFeed<'_>,
    feed_base: &str,
    feed_api_key: &str,
    profile: &SyncProfile,
    is_new: bool,
) {
    let (implementation, protocol) = implementation_for(feed.local);
    resource.name = feed.local.model.name.clone();
    resource.implementation = implementation.to_owned();
    resource.implementation_name = implementation.to_owned();
    resource.config_contract = if implementation == "Newznab" {
        "NewznabSettings".to_owned()
    } else {
        "TorznabSettings".to_owned()
    };
    resource.protocol = protocol.to_owned();
    resource.enable_rss = profile.enable_rss;
    resource.enable_automatic_search = profile.enable_automatic_search;
    resource.enable_interactive_search = profile.enable_interactive_search;
    resource.set_field(
        "baseUrl",
        Value::from(format!("{feed_base}/prowlarr/{}/", feed.local.model.id)),
    );
    resource.fields.retain(|field| field.name != "tvCategories");
    resource.set_field("apiPath", Value::from("/api"));
    resource.set_field("apiKey", Value::from(feed_api_key));
    resource.set_field("categories", category_value(&feed.categories));
    if kind == AppKind::Sonarr {
        resource.set_field("animeCategories", category_value(&feed.anime_categories));
    }
    if implementation == "Torznab" {
        match (profile.minimum_seeders, is_new) {
            (Some(value), _) => resource.set_field("minimumSeeders", Value::from(value)),
            (None, true) => resource.set_field("minimumSeeders", Value::from(0)),
            (None, false) => {}
        }
    } else {
        resource
            .fields
            .retain(|field| field.name != "minimumSeeders");
    }
}

fn client_for(state: &AppState, app: &App, api_key: &str) -> Result<IndexerSyncClient, Problem> {
    let kind = AppKind::parse(&app.model.kind).ok_or_else(|| {
        Problem::conflict(
            "indexer_app_invalid_kind",
            "The app entry has an unknown kind",
        )
    })?;
    Ok(IndexerSyncClient::new(
        state.http.clone(),
        &app.model.url,
        api_key,
        kind,
    ))
}

/// Syncs one app entry and records the result.
pub async fn sync_app(
    state: &AppState,
    app: &App,
    public_base: Option<&str>,
) -> Result<SyncReport, Problem> {
    let kind = AppKind::parse(&app.model.kind).ok_or_else(|| {
        Problem::conflict(
            "indexer_app_invalid_kind",
            "The app entry has an unknown kind",
        )
    })?;
    let mut report = SyncReport {
        app_id: app.model.id,
        app_name: app.model.name.clone(),
        kind: app.model.kind.clone(),
        ..Default::default()
    };
    if app.model.sync_level == store::SYNC_OFF {
        report.notes.push("Sync is off.".to_owned());
        return Ok(report);
    }
    let result = sync_app_inner(state, app, kind, &mut report, public_base).await;
    match &result {
        Ok(()) => {
            store::record_sync(&state.db, app.model.id, "ok", None)
                .await
                .map_err(failed)?;
        }
        Err(problem) => {
            let text = problem
                .detail
                .clone()
                .unwrap_or_else(|| problem.title.clone());
            if let Err(error) =
                store::record_sync(&state.db, app.model.id, "failed", Some(&text)).await
            {
                tracing::error!(%error, app = app.model.id, "record indexer sync failure");
            }
        }
    }
    result?;
    Ok(report)
}

async fn sync_app_inner(
    state: &AppState,
    app: &App,
    kind: AppKind,
    report: &mut SyncReport,
    public_base: Option<&str>,
) -> Result<(), Problem> {
    if kind.is_book() {
        return sync_book_app_inner(state, app, kind, report, public_base).await;
    }
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let feed_key = db::secret::decrypt(&state.secrets, &app.model.feed_api_key)
        .map_err(|_| key_unreadable("feed API key"))?;
    let base = match public_base {
        Some(base) => base.to_owned(),
        None => scheduled_base(state)
            .await
            .map_err(|reason| Problem::conflict("indexer_sync_base_url", &reason))?,
    };
    let client = client_for(state, app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let remote_by_id: HashMap<i32, RemoteIndexer> =
        remote.into_iter().map(|item| (item.id, item)).collect();
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let profile = load_profile(state).await?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let mut links_by_local: HashMap<i32, indexer_app_links::Model> = HashMap::new();
    for link in &links {
        if let Some(indexer_id) = link.indexer_id {
            links_by_local.insert(indexer_id, link.clone());
        }
    }
    let mut desired: BTreeMap<i32, DesiredFeed<'_>> = BTreeMap::new();
    for indexer in &local {
        if let Some(feed) = desired_feed(indexer, app, &app_categories) {
            desired.insert(indexer.model.id, feed);
        }
    }
    let full = app.model.sync_level == store::SYNC_FULL;
    let mut errors: Vec<String> = Vec::new();
    let mut skipped_links = 0u32;

    // Remove feeds this app entry owns that are no longer selected, or whose
    // local indexer was deleted. Nothing unlinked is ever removed.
    for link in &links {
        let still_wanted = link
            .indexer_id
            .is_some_and(|indexer_id| desired.contains_key(&indexer_id));
        if still_wanted {
            continue;
        }
        let remote_ref = store::RemoteRef::numeric(link.app_indexer_id);
        if let Some(current) = remote_by_id.get(&link.app_indexer_id) {
            if !has_our_feed_path(current, link.local_indexer_id) {
                store::link_delete(&state.db, app.model.id, &remote_ref)
                    .await
                    .map_err(failed)?;
                report.notes.push(format!(
                    "Dropped the link for {}: the app indexer is no longer this server's feed.",
                    link.local_name
                ));
                skipped_links += 1;
                continue;
            }
            match client.delete_indexer(link.app_indexer_id).await {
                Ok(()) => report.removed += 1,
                Err(SyncError::NotFound(_)) => {
                    report.notes.push(format!(
                        "Feed {} was already gone from the app.",
                        link.local_name
                    ));
                }
                Err(error) if error.stops_sync() => return Err(app_error(error)),
                Err(error) => {
                    let message = format!("Could not remove {}: {error}", link.local_name);
                    report.notes.push(message.clone());
                    errors.push(message);
                    continue;
                }
            }
        } else {
            report.unchanged += 1;
        }
        store::link_delete(&state.db, app.model.id, &remote_ref)
            .await
            .map_err(failed)?;
    }

    for feed in desired.values() {
        let local_id = feed.local.model.id;
        let existing_link = links_by_local.get(&local_id);
        if let Some(link) = existing_link
            && let Some(current) = remote_by_id.get(&link.app_indexer_id)
        {
            let remote_ref = store::RemoteRef::numeric(link.app_indexer_id);
            if !has_our_feed_path(current, link.local_indexer_id) {
                store::link_delete(&state.db, app.model.id, &remote_ref)
                    .await
                    .map_err(failed)?;
                report.notes.push(format!(
                    "Dropped the link for {}: the app indexer is no longer this server's feed.",
                    feed.local.model.name
                ));
                skipped_links += 1;
                continue;
            }
            if !full {
                report.unchanged += 1;
                if link.local_name != feed.local.model.name {
                    store::link_put(
                        &state.db,
                        app.model.id,
                        &remote_ref,
                        Some(local_id),
                        local_id,
                        &feed.local.model.name,
                        &link.source,
                    )
                    .await
                    .map_err(failed)?;
                }
                continue;
            }
            let mut wanted = current.clone();
            apply_managed(
                &mut wanted,
                kind,
                feed,
                &base,
                feed_key.expose(),
                &profile,
                false,
            );
            if same_resource(&wanted, current) {
                report.unchanged += 1;
            } else {
                match client.update_indexer(&wanted).await {
                    Ok(_) => {
                        report.updated += 1;
                        report
                            .notes
                            .push(format!("Updated {}.", feed.local.model.name));
                    }
                    Err(error) if error.stops_sync() => return Err(app_error(error)),
                    Err(error) => {
                        let message =
                            format!("Could not update {}: {error}", feed.local.model.name);
                        report.notes.push(message.clone());
                        errors.push(message);
                        continue;
                    }
                }
            }
            if link.local_name != feed.local.model.name {
                store::link_put(
                    &state.db,
                    app.model.id,
                    &remote_ref,
                    Some(local_id),
                    local_id,
                    &feed.local.model.name,
                    &link.source,
                )
                .await
                .map_err(failed)?;
            }
            continue;
        }
        let mut created = new_resource(kind, feed);
        apply_managed(
            &mut created,
            kind,
            feed,
            &base,
            feed_key.expose(),
            &profile,
            true,
        );
        match client.create_indexer(&created).await {
            Ok(saved) => {
                let source = existing_link.map_or(store::LINK_CREATED, |link| link.source.as_str());
                store::link_put(
                    &state.db,
                    app.model.id,
                    &store::RemoteRef::numeric(saved.id),
                    Some(local_id),
                    local_id,
                    &feed.local.model.name,
                    source,
                )
                .await
                .map_err(failed)?;
                report.created += 1;
                report
                    .notes
                    .push(format!("Added {}.", feed.local.model.name));
            }
            Err(error) if error.stops_sync() => return Err(app_error(error)),
            Err(error) => {
                let message = format!("Could not add {}: {error}", feed.local.model.name);
                report.notes.push(message.clone());
                errors.push(message);
            }
        }
    }
    report.skipped = (local.len() as u32).saturating_sub(desired.len() as u32) + skipped_links;
    if errors.is_empty() {
        Ok(())
    } else {
        let mut problem = Problem::new(
            StatusCode::BAD_GATEWAY,
            "indexer_app_failed",
            "Some feeds failed",
        );
        problem.detail = Some(errors.join("; "));
        Err(problem)
    }
}

fn book_client_for(
    state: &AppState,
    app: &App,
    api_key: &str,
) -> Result<BookIndexerClient, Problem> {
    let kind = AppKind::parse(&app.model.kind).ok_or_else(|| {
        Problem::conflict(
            "indexer_app_invalid_kind",
            "The app entry has an unknown kind",
        )
    })?;
    if !kind.is_book() {
        return Err(Problem::conflict(
            "indexer_app_invalid_kind",
            "The app entry is not a book app",
        ));
    }
    Ok(BookIndexerClient::new(
        state.http.clone(),
        &app.model.url,
        api_key,
        kind,
    ))
}

fn book_provider_type_for(local: &LocalIndexer) -> ProviderType {
    if implementation_for(local).0 == "Newznab" {
        ProviderType::Newznab
    } else {
        ProviderType::Torznab
    }
}

fn book_indexer_for(
    feed: &DesiredFeed<'_>,
    base: &str,
    feed_key: &str,
    kind: AppKind,
) -> BookIndexer {
    let provider_type = book_provider_type_for(feed.local);
    let categories: Vec<i32> = if kind == AppKind::LazyLibrarian {
        feed.categories
            .iter()
            .copied()
            .filter(|id| (3000..4000).contains(id) || (7000..8000).contains(id))
            .collect()
    } else {
        feed.categories.clone()
    };
    BookIndexer::new(
        provider_type,
        &feed.local.model.name,
        &format!("{base}/prowlarr/{}/api", feed.local.model.id),
        feed_key,
        &categories,
        true,
    )
}

fn has_our_book_feed_path(remote: &BookIndexer, local_indexer_id: i32) -> bool {
    let Ok(url) = url::Url::parse(remote.host.trim()) else {
        return false;
    };
    url.path()
        .trim_end_matches('/')
        .ends_with(&format!("/prowlarr/{local_indexer_id}/api"))
}

async fn sync_book_app_inner(
    state: &AppState,
    app: &App,
    kind: AppKind,
    report: &mut SyncReport,
    public_base: Option<&str>,
) -> Result<(), Problem> {
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let feed_key = db::secret::decrypt(&state.secrets, &app.model.feed_api_key)
        .map_err(|_| key_unreadable("feed API key"))?;
    let base = match public_base {
        Some(base) => base.to_owned(),
        None => scheduled_base(state)
            .await
            .map_err(|reason| Problem::conflict("indexer_sync_base_url", &reason))?,
    };
    let client = book_client_for(state, app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let mut remote_by_key: HashMap<(ProviderType, String), BookIndexer> = HashMap::new();
    for item in remote {
        let key = (item.provider_type, item.name.clone());
        remote_by_key.insert(key, item);
    }
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let mut links_by_local: HashMap<i32, indexer_app_links::Model> = HashMap::new();
    for link in &links {
        if let Some(indexer_id) = link.indexer_id {
            links_by_local.insert(indexer_id, link.clone());
        }
    }
    let mut desired: BTreeMap<i32, DesiredFeed<'_>> = BTreeMap::new();
    for indexer in &local {
        if let Some(feed) = desired_feed(indexer, app, &app_categories) {
            desired.insert(indexer.model.id, feed);
        }
    }
    let full = app.model.sync_level == store::SYNC_FULL;
    let mut errors: Vec<String> = Vec::new();
    let mut skipped_links = 0u32;

    for link in &links {
        let still_wanted = link
            .indexer_id
            .is_some_and(|indexer_id| desired.contains_key(&indexer_id));
        if still_wanted {
            continue;
        }
        let remote_ref = store::RemoteRef::of_link(link);
        let current = ProviderType::parse(&link.app_provider_type).and_then(|provider_type| {
            remote_by_key.get(&(provider_type, link.app_indexer_name.clone()))
        });
        if let Some(current) = current {
            if !has_our_book_feed_path(current, link.local_indexer_id) {
                store::link_delete(&state.db, app.model.id, &remote_ref)
                    .await
                    .map_err(failed)?;
                report.notes.push(format!(
                    "Dropped the link for {}: the app indexer is no longer this server's feed.",
                    link.local_name
                ));
                skipped_links += 1;
                continue;
            }
            match client.delete_indexer(current).await {
                Ok(()) => report.removed += 1,
                Err(SyncError::NotFound(_)) => {
                    report.notes.push(format!(
                        "Feed {} was already gone from the app.",
                        link.local_name
                    ));
                }
                Err(error) if error.stops_sync() => return Err(app_error(error)),
                Err(error) => {
                    let message = format!("Could not remove {}: {error}", link.local_name);
                    report.notes.push(message.clone());
                    errors.push(message);
                    continue;
                }
            }
        } else {
            report.unchanged += 1;
        }
        store::link_delete(&state.db, app.model.id, &remote_ref)
            .await
            .map_err(failed)?;
    }

    for feed in desired.values() {
        let local_id = feed.local.model.id;
        let existing_link = links_by_local.get(&local_id);
        if let Some(link) = existing_link
            && let Some(provider_type) = ProviderType::parse(&link.app_provider_type)
            && let Some(current) =
                remote_by_key.get(&(provider_type, link.app_indexer_name.clone()))
        {
            if !has_our_book_feed_path(current, link.local_indexer_id) {
                store::link_delete(&state.db, app.model.id, &store::RemoteRef::of_link(link))
                    .await
                    .map_err(failed)?;
                report.notes.push(format!(
                    "Dropped the link for {}: the app indexer is no longer this server's feed.",
                    feed.local.model.name
                ));
                skipped_links += 1;
                continue;
            }
            if !full {
                report.unchanged += 1;
                if link.local_name != feed.local.model.name {
                    store::link_put(
                        &state.db,
                        app.model.id,
                        &store::RemoteRef::of_link(link),
                        Some(local_id),
                        local_id,
                        &feed.local.model.name,
                        &link.source,
                    )
                    .await
                    .map_err(failed)?;
                }
                continue;
            }
            let wanted = book_indexer_for(feed, &base, feed_key.expose(), kind);
            if wanted.same_managed(current) {
                report.unchanged += 1;
                if link.local_name != feed.local.model.name {
                    store::link_put(
                        &state.db,
                        app.model.id,
                        &store::RemoteRef::of_link(link),
                        Some(local_id),
                        local_id,
                        &feed.local.model.name,
                        &link.source,
                    )
                    .await
                    .map_err(failed)?;
                }
                continue;
            }
            if wanted.provider_type != current.provider_type {
                match client.delete_indexer(current).await {
                    Ok(()) | Err(SyncError::NotFound(_)) => {}
                    Err(error) if error.stops_sync() => return Err(app_error(error)),
                    Err(error) => {
                        let message =
                            format!("Could not update {}: {error}", feed.local.model.name);
                        report.notes.push(message.clone());
                        errors.push(message);
                        continue;
                    }
                }
                match client.add_indexer(&wanted).await {
                    Ok(()) => {
                        store::link_put(
                            &state.db,
                            app.model.id,
                            &store::RemoteRef::named(wanted.provider_type.as_str(), &wanted.name),
                            Some(local_id),
                            local_id,
                            &feed.local.model.name,
                            &link.source,
                        )
                        .await
                        .map_err(failed)?;
                        report.updated += 1;
                        report
                            .notes
                            .push(format!("Updated {}.", feed.local.model.name));
                    }
                    Err(error) if error.stops_sync() => return Err(app_error(error)),
                    Err(error) => {
                        let message =
                            format!("Could not update {}: {error}", feed.local.model.name);
                        report.notes.push(message.clone());
                        errors.push(message);
                    }
                }
                continue;
            }
            match client.update_indexer(current, &wanted).await {
                Ok(()) => {
                    store::link_put(
                        &state.db,
                        app.model.id,
                        &store::RemoteRef::named(wanted.provider_type.as_str(), &wanted.name),
                        Some(local_id),
                        local_id,
                        &feed.local.model.name,
                        &link.source,
                    )
                    .await
                    .map_err(failed)?;
                    report.updated += 1;
                    report
                        .notes
                        .push(format!("Updated {}.", feed.local.model.name));
                }
                Err(error) if error.stops_sync() => return Err(app_error(error)),
                Err(error) => {
                    let message = format!("Could not update {}: {error}", feed.local.model.name);
                    report.notes.push(message.clone());
                    errors.push(message);
                }
            }
            continue;
        }
        let wanted = book_indexer_for(feed, &base, feed_key.expose(), kind);
        match client.add_indexer(&wanted).await {
            Ok(()) => {
                let source = existing_link.map_or(store::LINK_CREATED, |link| link.source.as_str());
                store::link_put(
                    &state.db,
                    app.model.id,
                    &store::RemoteRef::named(wanted.provider_type.as_str(), &wanted.name),
                    Some(local_id),
                    local_id,
                    &feed.local.model.name,
                    source,
                )
                .await
                .map_err(failed)?;
                report.created += 1;
                report
                    .notes
                    .push(format!("Added {}.", feed.local.model.name));
            }
            Err(error) if error.stops_sync() => return Err(app_error(error)),
            Err(error) => {
                let message = format!("Could not add {}: {error}", feed.local.model.name);
                report.notes.push(message.clone());
                errors.push(message);
            }
        }
    }
    report.skipped = (local.len() as u32).saturating_sub(desired.len() as u32) + skipped_links;
    if errors.is_empty() {
        Ok(())
    } else {
        let mut problem = Problem::new(
            StatusCode::BAD_GATEWAY,
            "indexer_app_failed",
            "Some feeds failed",
        );
        problem.detail = Some(errors.join("; "));
        Err(problem)
    }
}

fn same_resource(wanted: &RemoteIndexer, current: &RemoteIndexer) -> bool {
    let mut current = current.clone();
    if let Some(field) = current
        .fields
        .iter_mut()
        .find(|field| field.name == "apiKey")
        && field.value == "********"
        && let Some(desired) = wanted.field_value("apiKey")
    {
        field.value = desired.clone();
    }
    wanted == &current
}

fn has_our_feed_path(remote: &RemoteIndexer, local_indexer_id: i32) -> bool {
    let Some(base) = remote.field_text("baseUrl") else {
        return false;
    };
    let Ok(url) = url::Url::parse(base.trim()) else {
        return false;
    };
    url.path()
        .trim_end_matches('/')
        .ends_with(&format!("/prowlarr/{local_indexer_id}"))
}

fn new_resource(kind: AppKind, feed: &DesiredFeed<'_>) -> RemoteIndexer {
    let (implementation, protocol) = implementation_for(feed.local);
    RemoteIndexer::new(
        kind,
        &feed.local.model.name,
        implementation,
        protocol,
        true,
        true,
        true,
    )
}

async fn sync_many(state: &AppState, base: Option<&str>) -> Result<BulkSyncReport, Problem> {
    let apps = store::list(&state.db).await.map_err(failed)?;
    let mut outcomes = Vec::with_capacity(apps.len());
    for app in apps {
        let outcome = match sync_app(state, &app, base).await {
            Ok(report) => AppSyncOutcome {
                app_id: app.model.id,
                app_name: app.model.name.clone(),
                ok: true,
                error: None,
                report: Some(report),
            },
            Err(problem) => {
                let text = problem
                    .detail
                    .clone()
                    .unwrap_or_else(|| problem.title.clone());
                AppSyncOutcome {
                    app_id: app.model.id,
                    app_name: app.model.name.clone(),
                    ok: false,
                    error: Some(text),
                    report: None,
                }
            }
        };
        outcomes.push(outcome);
    }
    Ok(BulkSyncReport { apps: outcomes })
}

/// Syncs one app entry now.
#[utoipa::path(
    post,
    path = "/api/v1/indexer-apps/{id}/sync",
    tag = "indexer-sync",
    params(("id" = i32, Path, description = "App entry id")),
    responses(
        (status = 200, description = "What the sync changed", body = SyncReport),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such app entry", body = Problem),
        (status = 409, description = "A stored key cannot be read, or the base URL is unknown", body = Problem),
        (status = 502, description = "The app did not answer", body = Problem),
    )
)]
pub async fn sync_one(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    RequestBase(base): RequestBase,
    UrlPath(id): UrlPath<i32>,
) -> Result<Json<SyncReport>, Problem> {
    let _guard = state.indexer_sync_lock.lock().await;
    let app = load(&state, id).await?;
    remember_base(&state, &base).await?;
    let report = match sync_app(&state, &app, Some(&base)).await {
        Ok(report) => {
            let event = Event::new("indexer_app.synced")
                .target("indexer_app", id)
                .data(json!({
                    "name": &app.model.name,
                    "created": report.created,
                    "updated": report.updated,
                    "removed": report.removed,
                }));
            record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
            report
        }
        Err(problem) => {
            let event = Event::new("indexer_app.sync_failed")
                .target("indexer_app", id)
                .data(json!({ "name": &app.model.name, "code": &problem.code }));
            record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
            return Err(problem);
        }
    };
    Ok(Json(report))
}

/// Syncs every app entry. An app that fails does not stop the others.
#[utoipa::path(
    post,
    path = "/api/v1/indexer-apps/sync",
    tag = "indexer-sync",
    responses(
        (status = 200, description = "What the sync changed in each app", body = BulkSyncReport),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn sync_all(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    RequestBase(base): RequestBase,
) -> Result<Json<BulkSyncReport>, Problem> {
    let _guard = state.indexer_sync_lock.lock().await;
    remember_base(&state, &base).await?;
    let report = sync_many(&state, Some(&base)).await?;
    let bodies: Vec<Value> = report
        .apps
        .iter()
        .map(|outcome| {
            json!({
                "appId": outcome.app_id,
                "ok": outcome.ok,
                "error": outcome.error,
            })
        })
        .collect();
    let event = Event::new("indexer_app.synced_all")
        .target("indexer_app", "all")
        .data(json!({ "apps": bodies }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(report))
}

/// The remote indexer id a Prowlarr feed URL points at, when `remote_base`
/// lies under `prowlarr_url` and its first path segment is a positive number.
fn prowlarr_remote_id(prowlarr_url: &str, remote_base: &str) -> Option<i32> {
    let source = url::Url::parse(prowlarr_url.trim()).ok()?;
    let remote = url::Url::parse(remote_base.trim()).ok()?;
    if source.scheme() != remote.scheme()
        || !source.host_str()?.eq_ignore_ascii_case(remote.host_str()?)
        || source.port_or_known_default() != remote.port_or_known_default()
    {
        return None;
    }
    let mut source_path = source.path().trim_end_matches('/').to_owned();
    let lower = source_path.to_ascii_lowercase();
    if let Some(stripped) = lower.strip_suffix("/api/v1") {
        source_path = source_path[..stripped.len()].to_owned();
    }
    let remote_path = remote.path().trim_end_matches('/');
    let rest = if source_path.is_empty() || source_path == "/" {
        remote_path.trim_start_matches('/').to_owned()
    } else {
        let rest = remote_path.strip_prefix(&source_path)?;
        if !rest.is_empty() && !rest.starts_with('/') {
            return None;
        }
        rest.trim_start_matches('/').to_owned()
    };
    let first = rest.split('/').next()?;
    first.parse::<i32>().ok().filter(|id| *id > 0)
}

struct ProwlarrFeed {
    local_id: Option<i32>,
    local_name: Option<String>,
}

async fn prowlarr_source_maps(
    state: &AppState,
) -> Result<Vec<(String, HashMap<i32, i32>)>, Problem> {
    let sources = db::import_sources::list(&state.db).await.map_err(failed)?;
    let prowlarr_sources: Vec<_> = sources
        .into_iter()
        .filter(|source| source.kind == "prowlarr")
        .collect();
    let mut maps = Vec::with_capacity(prowlarr_sources.len());
    for source in prowlarr_sources {
        let map = db::import_sources::map_for(&state.db, source.id, db::import_sources::INDEXER)
            .await
            .map_err(failed)?;
        maps.push((source.url, map));
    }
    Ok(maps)
}

fn match_prowlarr_local_id(
    source_maps: &[(String, HashMap<i32, i32>)],
    local_by_id: &HashMap<i32, &LocalIndexer>,
    local_by_name: &HashMap<&str, &LocalIndexer>,
    name: &str,
    host: &str,
) -> Option<Option<i32>> {
    for (source_url, map) in source_maps {
        let Some(remote_id) = prowlarr_remote_id(source_url, host) else {
            continue;
        };
        let mapped = map
            .get(&remote_id)
            .copied()
            .filter(|id| local_by_id.contains_key(id));
        let by_name = local_by_name.get(name).map(|row| row.model.id);
        return Some(mapped.or(by_name));
    }
    None
}

/// Matches Prowlarr-created feeds in an app to local indexers, using the
/// configured Prowlarr import sources and their import map, with the indexer
/// name as a fallback.
async fn prowlarr_feeds(
    state: &AppState,
    remote: &[RemoteIndexer],
    links: &[indexer_app_links::Model],
) -> Result<Vec<(RemoteIndexer, ProwlarrFeed)>, Problem> {
    let source_maps = prowlarr_source_maps(state).await?;
    if source_maps.is_empty() {
        return Ok(Vec::new());
    }
    let local: Vec<LocalIndexer> = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let local_by_name: HashMap<&str, &LocalIndexer> = local
        .iter()
        .map(|row| (row.model.name.as_str(), row))
        .collect();
    let linked: HashSet<i32> = links.iter().map(|link| link.app_indexer_id).collect();
    let mut found = Vec::new();
    for item in remote {
        if linked.contains(&item.id) {
            continue;
        }
        let Some(base_url) = item.field_text("baseUrl") else {
            continue;
        };
        let Some(local_id) = match_prowlarr_local_id(
            &source_maps,
            &local_by_id,
            &local_by_name,
            &item.name,
            base_url,
        ) else {
            continue;
        };
        let matched = local_id.and_then(|id| local_by_id.get(&id).copied());
        found.push((
            item.clone(),
            ProwlarrFeed {
                local_id: matched.map(|row| row.model.id),
                local_name: matched.map(|row| row.model.name.clone()),
            },
        ));
    }
    Ok(found)
}

struct BookProwlarrFeed {
    local_id: Option<i32>,
    local_name: Option<String>,
}

async fn book_prowlarr_feeds(
    state: &AppState,
    remote: &[BookIndexer],
    links: &[indexer_app_links::Model],
) -> Result<Vec<(BookIndexer, BookProwlarrFeed)>, Problem> {
    let source_maps = prowlarr_source_maps(state).await?;
    if source_maps.is_empty() {
        return Ok(Vec::new());
    }
    let local: Vec<LocalIndexer> = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let local_by_name: HashMap<&str, &LocalIndexer> = local
        .iter()
        .map(|row| (row.model.name.as_str(), row))
        .collect();
    let linked: HashSet<(ProviderType, String)> = links
        .iter()
        .filter_map(|link| {
            Some((
                ProviderType::parse(&link.app_provider_type)?,
                link.app_indexer_name.clone(),
            ))
        })
        .collect();
    let mut found = Vec::new();
    for item in remote {
        if linked.contains(&(item.provider_type, item.name.clone())) {
            continue;
        }
        let Some(local_id) = match_prowlarr_local_id(
            &source_maps,
            &local_by_id,
            &local_by_name,
            &item.name,
            &item.host,
        ) else {
            continue;
        };
        let matched = local_id.and_then(|id| local_by_id.get(&id).copied());
        found.push((
            item.clone(),
            BookProwlarrFeed {
                local_id: matched.map(|row| row.model.id),
                local_name: matched.map(|row| row.model.name.clone()),
            },
        ));
    }
    Ok(found)
}

async fn takeover_book_preview(
    state: &AppState,
    app: &App,
) -> Result<Json<TakeoverPreview>, Problem> {
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let client = book_client_for(state, app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let linked_local: HashSet<i32> = links.iter().map(|link| link.local_indexer_id).collect();
    let feeds = book_prowlarr_feeds(state, &remote, &links).await?;
    let mut names_by_local: HashMap<i32, Vec<String>> = HashMap::new();
    for (item, feed) in &feeds {
        if let Some(local_id) = feed.local_id {
            names_by_local
                .entry(local_id)
                .or_default()
                .push(item.name.clone());
        }
    }
    let mut notes = Vec::new();
    let mut duplicate_noted: HashSet<i32> = HashSet::new();
    let candidates: Vec<TakeoverCandidate> = feeds
        .into_iter()
        .map(|(item, feed)| {
            let base_url = if item.host.trim().is_empty() {
                None
            } else {
                Some(item.host.clone())
            };
            let mut can_take_over = feed.local_id.is_some();
            let local_name = feed.local_name.clone().unwrap_or_default();
            if let Some(local_id) = feed.local_id {
                if linked_local.contains(&local_id) {
                    can_take_over = false;
                    notes.push(format!(
                        "Feed \"{}\" maps to local indexer \"{local_name}\", which is already synced to this app, and cannot be taken over.",
                        item.name
                    ));
                } else if let Some(local_indexer) = local_by_id.get(&local_id).copied() {
                    if desired_feed(local_indexer, app, &app_categories).is_none() {
                        can_take_over = false;
                        notes.push(format!(
                            "Feed \"{}\" maps to local indexer \"{local_name}\", which is not selected for this app entry, and cannot be taken over.",
                            item.name
                        ));
                    } else {
                        let local_type = book_provider_type_for(local_indexer);
                        if local_type != item.provider_type {
                            can_take_over = false;
                            notes.push(format!(
                                "Feed \"{}\" is a {} provider but local indexer \"{local_name}\" is {}, and cannot be taken over.",
                                item.name,
                                item.provider_type.display_name(),
                                local_type.display_name()
                            ));
                        }
                    }
                } else {
                    can_take_over = false;
                    notes.push(format!(
                        "Feed \"{}\" maps to a local indexer that no longer exists and cannot be taken over.",
                        item.name
                    ));
                }
                if names_by_local
                    .get(&local_id)
                    .is_some_and(|names| names.len() > 1)
                    && duplicate_noted.insert(local_id)
                {
                    let names = names_by_local
                        .get(&local_id)
                        .map(|names| names.join(", "))
                        .unwrap_or_default();
                    notes.push(format!(
                        "Feeds {names} map to local indexer \"{local_name}\". Choose one of them."
                    ));
                }
            } else {
                notes.push(format!(
                    "Feed \"{}\" has no matching local indexer and cannot be taken over. Run the Prowlarr import first.",
                    item.name
                ));
            }
            TakeoverCandidate {
                app_indexer_id: 0,
                app_indexer_key: Some(item.remote_key()),
                name: item.name,
                implementation: item.provider_type.display_name().to_owned(),
                protocol: item.provider_type.protocol().to_owned(),
                base_url,
                local_indexer_id: feed.local_id,
                local_indexer_name: feed.local_name,
                can_take_over,
            }
        })
        .collect();
    if candidates.is_empty() {
        notes.push(
            "No Prowlarr-created feeds were found. Only feeds whose URL belongs to a configured Prowlarr import source are listed.".to_owned(),
        );
    }
    Ok(Json(TakeoverPreview { candidates, notes }))
}

async fn takeover_book(
    state: &AppState,
    app: &App,
    kind: AppKind,
    caller: &Caller,
    ip: &ClientIp,
    base: &str,
    selected: Vec<String>,
) -> Result<Json<TakeoverReport>, Problem> {
    if selected.is_empty() {
        return Err(Problem::validation(
            "appIndexerKeys",
            "must name at least one feed",
        ));
    }
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let feed_key = db::secret::decrypt(&state.secrets, &app.model.feed_api_key)
        .map_err(|_| key_unreadable("feed API key"))?;
    remember_base(state, base).await?;
    let client = book_client_for(state, app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let feeds = book_prowlarr_feeds(state, &remote, &links).await?;
    let mut chosen = Vec::new();
    let mut chosen_local: HashSet<i32> = HashSet::new();
    for key in &selected {
        let Some((item, feed)) = feeds.iter().find(|(item, _)| item.remote_key() == *key) else {
            return Err(Problem::validation(
                "appIndexerKeys",
                "must name Prowlarr feeds shown in the takeover preview",
            ));
        };
        let Some(local_id) = feed.local_id else {
            return Err(Problem::validation(
                "appIndexerKeys",
                "must name feeds with a matching local indexer",
            ));
        };
        if links.iter().any(|link| link.local_indexer_id == local_id) {
            return Err(Problem::validation(
                "appIndexerKeys",
                "must not name a feed whose local indexer is already synced to this app",
            ));
        }
        if !chosen_local.insert(local_id) {
            return Err(Problem::validation(
                "appIndexerKeys",
                "must not name two feeds that map to the same local indexer",
            ));
        }
        chosen.push((item.clone(), local_id));
    }
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let mut names = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();
    let mut updates = Vec::new();
    for (item, local_id) in chosen {
        let Some(local_indexer) = local_by_id.get(&local_id).copied() else {
            return Err(Problem::validation(
                "appIndexerKeys",
                "must name feeds with an existing local indexer",
            ));
        };
        let Some(feed) = desired_feed(local_indexer, app, &app_categories) else {
            notes.push(format!(
                "Feed \"{}\" is not selected for this app entry and was left out.",
                item.name
            ));
            continue;
        };
        let wanted = book_indexer_for(&feed, base, feed_key.expose(), kind);
        if wanted.provider_type != item.provider_type {
            let message = format!(
                "Could not take over {}: the provider type cannot change",
                feed.local.model.name
            );
            notes.push(message.clone());
            errors.push(message);
            continue;
        }
        updates.push((local_indexer.model.id, item.clone(), wanted));
    }
    for (local_id, current, wanted) in updates {
        let local_name = local_by_id
            .get(&local_id)
            .map(|row| row.model.name.clone())
            .unwrap_or_default();
        match client.update_indexer(&current, &wanted).await {
            Ok(()) => {
                store::link_put(
                    &state.db,
                    app.model.id,
                    &store::RemoteRef::named(wanted.provider_type.as_str(), &wanted.name),
                    Some(local_id),
                    local_id,
                    &local_name,
                    store::LINK_TAKEN_OVER,
                )
                .await
                .map_err(failed)?;
                names.push(local_name);
            }
            Err(error) if error.stops_sync() => {
                if names.is_empty() {
                    return Err(app_error(error));
                }
                let message = format!("Could not take over {local_name}: {error}");
                notes.push(message.clone());
                errors.push(message);
                break;
            }
            Err(error) => {
                let message = format!("Could not take over {local_name}: {error}");
                notes.push(message.clone());
                errors.push(message);
            }
        }
    }
    let taken_over = names.len() as u32;
    if !names.is_empty() {
        record_takeover_event(
            state,
            caller,
            ip,
            app.model.id,
            &app.model.name,
            &names,
            &errors,
        )
        .await;
    }
    if taken_over == 0 && !errors.is_empty() {
        let mut problem = Problem::new(
            StatusCode::BAD_GATEWAY,
            "indexer_app_failed",
            "The takeover failed",
        );
        problem.detail = Some(errors.join("; "));
        return Err(problem);
    }
    Ok(Json(TakeoverReport {
        taken_over,
        names,
        notes,
        errors,
    }))
}

/// Lists the Prowlarr-created feeds of one app and the local indexer each
/// would become, without changing anything.
#[utoipa::path(
    get,
    path = "/api/v1/indexer-apps/{id}/takeover-preview",
    tag = "indexer-sync",
    params(("id" = i32, Path, description = "App entry id")),
    responses(
        (status = 200, description = "The feeds that can be taken over", body = TakeoverPreview),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such app entry", body = Problem),
        (status = 502, description = "The app did not answer", body = Problem),
    )
)]
pub async fn takeover_preview(
    _: Require<IndexersManage>,
    State(state): State<AppState>,
    UrlPath(id): UrlPath<i32>,
) -> Result<Json<TakeoverPreview>, Problem> {
    let app = load(&state, id).await?;
    if AppKind::parse(&app.model.kind).is_some_and(AppKind::is_book) {
        return takeover_book_preview(&state, &app).await;
    }
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let client = client_for(&state, &app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let linked_local: HashSet<i32> = links.iter().map(|link| link.local_indexer_id).collect();
    let feeds = prowlarr_feeds(&state, &remote, &links).await?;
    let mut names_by_local: HashMap<i32, Vec<String>> = HashMap::new();
    for (item, feed) in &feeds {
        if let Some(local_id) = feed.local_id {
            names_by_local
                .entry(local_id)
                .or_default()
                .push(item.name.clone());
        }
    }
    let mut notes = Vec::new();
    let mut duplicate_noted: HashSet<i32> = HashSet::new();
    let candidates: Vec<TakeoverCandidate> = feeds
        .into_iter()
        .map(|(item, feed)| {
            let base_url = item.field_text("baseUrl").map(str::to_owned);
            let mut can_take_over = feed.local_id.is_some();
            let local_name = feed.local_name.clone().unwrap_or_default();
            if let Some(local_id) = feed.local_id {
                if linked_local.contains(&local_id) {
                    can_take_over = false;
                    notes.push(format!(
                        "Feed \"{}\" maps to local indexer \"{local_name}\", which is already synced to this app, and cannot be taken over.",
                        item.name
                    ));
                } else if let Some(local_indexer) = local_by_id.get(&local_id).copied() {
                    if desired_feed(local_indexer, &app, &app_categories).is_none() {
                        can_take_over = false;
                        notes.push(format!(
                            "Feed \"{}\" maps to local indexer \"{local_name}\", which is not selected for this app entry, and cannot be taken over.",
                            item.name
                        ));
                    }
                } else {
                    can_take_over = false;
                    notes.push(format!(
                        "Feed \"{}\" maps to a local indexer that no longer exists and cannot be taken over.",
                        item.name
                    ));
                }
                if names_by_local
                    .get(&local_id)
                    .is_some_and(|names| names.len() > 1)
                    && duplicate_noted.insert(local_id)
                {
                    let names = names_by_local
                        .get(&local_id)
                        .map(|names| names.join(", "))
                        .unwrap_or_default();
                    notes.push(format!(
                        "Feeds {names} map to local indexer \"{local_name}\". Choose one of them."
                    ));
                }
            } else {
                notes.push(format!(
                    "Feed \"{}\" has no matching local indexer and cannot be taken over. Run the Prowlarr import first.",
                    item.name
                ));
            }
            TakeoverCandidate {
                app_indexer_id: item.id,
                app_indexer_key: None,
                name: item.name,
                implementation: item.implementation,
                protocol: item.protocol,
                base_url,
                local_indexer_id: feed.local_id,
                local_indexer_name: feed.local_name,
                can_take_over,
            }
        })
        .collect();
    if candidates.is_empty() {
        notes.push(
            "No Prowlarr-created feeds were found. Only feeds whose URL belongs to a configured Prowlarr import source are listed.".to_owned(),
        );
    }
    Ok(Json(TakeoverPreview { candidates, notes }))
}

/// Takes over the selected Prowlarr-created feeds: each becomes a feed of
/// this server and is linked so later syncs manage it.
#[utoipa::path(
    post,
    path = "/api/v1/indexer-apps/{id}/takeover",
    tag = "indexer-sync",
    params(("id" = i32, Path, description = "App entry id")),
    request_body = TakeoverRequest,
    responses(
        (status = 200, description = "The feeds that were taken over", body = TakeoverReport),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such app entry", body = Problem),
        (status = 422, description = "A selected feed cannot be taken over", body = Problem),
        (status = 502, description = "The app did not answer", body = Problem),
    )
)]
pub async fn takeover(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    RequestBase(base): RequestBase,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<TakeoverRequest>,
) -> Result<Json<TakeoverReport>, Problem> {
    let TakeoverRequest {
        app_indexer_ids,
        app_indexer_keys,
    } = body;
    let mut selected = app_indexer_ids.unwrap_or_default();
    selected.sort_unstable();
    selected.dedup();
    let mut selected_keys = app_indexer_keys.unwrap_or_default();
    selected_keys.sort();
    selected_keys.dedup();
    let _guard = state.indexer_sync_lock.lock().await;
    let app = load(&state, id).await?;
    let kind = AppKind::parse(&app.model.kind).ok_or_else(|| {
        Problem::conflict(
            "indexer_app_invalid_kind",
            "The app entry has an unknown kind",
        )
    })?;
    if kind.is_book() {
        return takeover_book(&state, &app, kind, &caller, &ip, &base, selected_keys).await;
    }
    if selected.is_empty() {
        return Err(Problem::validation(
            "appIndexerIds",
            "must name at least one feed",
        ));
    }
    let api_key = db::secret::decrypt(&state.secrets, &app.model.api_key)
        .map_err(|_| key_unreadable("API key"))?;
    let feed_key = db::secret::decrypt(&state.secrets, &app.model.feed_api_key)
        .map_err(|_| key_unreadable("feed API key"))?;
    remember_base(&state, &base).await?;
    let client = client_for(&state, &app, api_key.expose())?;
    let remote = client.indexers().await.map_err(app_error)?;
    let links = store::links_for(&state.db, app.model.id)
        .await
        .map_err(failed)?;
    let feeds = prowlarr_feeds(&state, &remote, &links).await?;
    let mut chosen = Vec::new();
    let mut chosen_local: HashSet<i32> = HashSet::new();
    for app_indexer_id in &selected {
        let Some((item, feed)) = feeds.iter().find(|(item, _)| item.id == *app_indexer_id) else {
            return Err(Problem::validation(
                "appIndexerIds",
                "must name Prowlarr feeds shown in the takeover preview",
            ));
        };
        let Some(local_id) = feed.local_id else {
            return Err(Problem::validation(
                "appIndexerIds",
                "must name feeds with a matching local indexer",
            ));
        };
        if links.iter().any(|link| link.local_indexer_id == local_id) {
            return Err(Problem::validation(
                "appIndexerIds",
                "must not name a feed whose local indexer is already synced to this app",
            ));
        }
        if !chosen_local.insert(local_id) {
            return Err(Problem::validation(
                "appIndexerIds",
                "must not name two feeds that map to the same local indexer",
            ));
        }
        chosen.push((item.clone(), local_id));
    }
    let local = db::indexers::list(&state.db).await.map_err(failed)?;
    let local_by_id: HashMap<i32, &LocalIndexer> =
        local.iter().map(|row| (row.model.id, row)).collect();
    let app_categories: Vec<i32> =
        serde_json::from_value(app.model.categories.clone()).map_err(failed)?;
    let profile = load_profile(&state).await?;
    let mut names = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();
    // Validate every selection before changing the app.
    let mut updates = Vec::new();
    for (item, local_id) in chosen {
        let Some(local_indexer) = local_by_id.get(&local_id).copied() else {
            return Err(Problem::validation(
                "appIndexerIds",
                "must name feeds with an existing local indexer",
            ));
        };
        let Some(feed) = desired_feed(local_indexer, &app, &app_categories) else {
            notes.push(format!(
                "Feed \"{}\" is not selected for this app entry and was left out.",
                item.name
            ));
            continue;
        };
        let mut wanted = item.clone();
        apply_managed(
            &mut wanted,
            kind,
            &feed,
            &base,
            feed_key.expose(),
            &profile,
            false,
        );
        updates.push((local_indexer.model.id, wanted));
    }
    for (local_id, wanted) in updates {
        let local_name = local_by_id
            .get(&local_id)
            .map(|row| row.model.name.clone())
            .unwrap_or_default();
        match client.update_indexer(&wanted).await {
            Ok(saved) => {
                store::link_put(
                    &state.db,
                    app.model.id,
                    &store::RemoteRef::numeric(saved.id),
                    Some(local_id),
                    local_id,
                    &local_name,
                    store::LINK_TAKEN_OVER,
                )
                .await
                .map_err(failed)?;
                names.push(local_name);
            }
            Err(error) if error.stops_sync() => {
                if names.is_empty() {
                    return Err(app_error(error));
                }
                let message = format!("Could not take over {local_name}: {error}");
                notes.push(message.clone());
                errors.push(message);
                break;
            }
            Err(error) => {
                let message = format!("Could not take over {local_name}: {error}");
                notes.push(message.clone());
                errors.push(message);
            }
        }
    }
    let taken_over = names.len() as u32;
    if !names.is_empty() {
        record_takeover_event(&state, &caller, &ip, id, &app.model.name, &names, &errors).await;
    }
    if taken_over == 0 && !errors.is_empty() {
        let mut problem = Problem::new(
            StatusCode::BAD_GATEWAY,
            "indexer_app_failed",
            "The takeover failed",
        );
        problem.detail = Some(errors.join("; "));
        return Err(problem);
    }
    Ok(Json(TakeoverReport {
        taken_over,
        names,
        notes,
        errors,
    }))
}

async fn record_takeover_event(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    app_id: i32,
    app_name: &str,
    names: &[String],
    errors: &[String],
) {
    let event = Event::new("indexer_app.takeover")
        .target("indexer_app", app_id)
        .data(json!({
            "name": app_name,
            "takenOver": names.len(),
            "names": names,
            "errors": errors,
        }));
    record(state, &Actor::of(state, caller).await, ip, event).await;
}

/// The scheduled sync task: every app runs even when one is offline.
pub(crate) async fn run_scheduled(state: &AppState) -> Result<(), String> {
    let _guard = state.indexer_sync_lock.lock().await;
    let base = scheduled_base(state).await?;
    let report = sync_many(state, Some(&base)).await.map_err(|problem| {
        problem
            .detail
            .clone()
            .unwrap_or_else(|| problem.title.clone())
    })?;
    let failures: Vec<String> = report
        .apps
        .iter()
        .filter(|outcome| !outcome.ok)
        .map(|outcome| {
            format!(
                "{}: {}",
                outcome.app_name,
                outcome.error.as_deref().unwrap_or("failed")
            )
        })
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} app(s) failed: {}",
            failures.len(),
            failures.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prowlarr_remote_id_requires_a_slash_boundary_after_the_source_path() {
        assert_eq!(
            prowlarr_remote_id(
                "http://prowlarr:9696/prowlarr",
                "http://prowlarr:9696/prowlarr/5/"
            ),
            Some(5)
        );
        assert_eq!(
            prowlarr_remote_id(
                "http://prowlarr:9696/prowlarr/api/v1",
                "http://prowlarr:9696/prowlarr/5/"
            ),
            Some(5)
        );
        assert_eq!(
            prowlarr_remote_id("http://prowlarr:9696", "http://prowlarr:9696/5/"),
            Some(5)
        );
        assert_eq!(
            prowlarr_remote_id(
                "http://prowlarr:9696/prowlarr",
                "http://prowlarr:9696/prowlarr2/5/"
            ),
            None
        );
        assert_eq!(
            prowlarr_remote_id(
                "http://prowlarr:9696/prowlarr",
                "http://prowlarr:9696/prowlarr-old/5/"
            ),
            None
        );
        assert_eq!(
            prowlarr_remote_id(
                "http://prowlarr:9696/prowlarr",
                "http://other:9696/prowlarr/5/"
            ),
            None
        );
    }
}
