//! Indexers (docs/04-database.md, docs/08-integrations.md). The API key is
//! write-only: no response and no audit entry carries it.

use std::collections::{BTreeMap, HashMap};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::entities::indexers as indexer_rows;
use db::indexers::{Indexer as Stored, IndexerError, Values};
use db::secret::{Secret, encrypt};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use unseenarr_core::http::check_url_text;
use unseenarr_core::indexer::{self, IndexerError as CoreIndexerError};
use unseenarr_core::seed_obligation::SeedRule;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{IndexersManage, IndexersRead, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::definition_indexers;
use crate::error::Problem;
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success};
use crate::indexer_factory::{BuildError, IndexerFactory, is_supported_kind};

const DEFAULT_PRIORITY: i32 = 25;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Indexer {
    id: i32,
    name: String,
    /// `torznab`, `newznab` or `cardigann`.
    kind: String,
    url: String,
    /// The stored definition a Cardigann indexer runs. Null for other kinds.
    definition_id: Option<String>,
    /// The non-secret definition setting values. Null for other kinds; secret
    /// settings are never returned.
    settings: Option<BTreeMap<String, String>>,
    /// The key itself is never returned.
    has_api_key: bool,
    /// A key is stored but cannot be decrypted: enter it again.
    api_key_must_be_reentered: bool,
    /// Torznab or Newznab category ids to search, for example `2000` for movies.
    categories: Vec<i32>,
    /// Torznab category ids to search for shows, for example `[5000]`.
    /// Empty: TV search uses `categories`.
    tv_categories: Vec<i32>,
    /// 1 to 50. The lower number wins when two releases tie.
    priority: i32,
    /// The proxy for this indexer's traffic. Null connects directly.
    proxy_id: Option<i32>,
    /// Minimum seconds between requests to this indexer, and a floor under
    /// every back-off wait (issue #336).
    minimum_delay_seconds: i32,
    /// Maximum queries per `queryLimitPeriod` (issue #724). Zero: no limit.
    query_limit: i32,
    /// The window of `queryLimit`: `hour` or `day` (issue #724).
    query_limit_period: String,
    /// Maximum grabs per `grabLimitPeriod` (issue #724). Zero: no limit.
    grab_limit: i32,
    /// The window of `grabLimit`: `hour` or `day` (issue #724).
    grab_limit_period: String,
    /// Request timeout in seconds for every request to this indexer (issue #724).
    request_timeout_seconds: i32,
    /// Releases from this indexer with fewer seeders are rejected (issue
    /// #725). Null keeps the `search.minimum_seeders` setting.
    minimum_seeders: Option<i32>,
    /// Seed ratio goal sent to qBittorrent when it adds a torrent from this
    /// indexer (issue #725). Null keeps the client's global rule.
    seed_ratio: Option<f64>,
    /// Seeding time goal in minutes sent to qBittorrent (issue #725). Null
    /// keeps the client's global rule.
    seed_time_minutes: Option<i32>,
    /// Seeding time goal in minutes for season packs (issue #725). Null
    /// falls back to `seedTimeMinutes`.
    season_pack_seed_time_minutes: Option<i32>,
    /// How a seeding obligation from this indexer combines its ratio and
    /// seed time minimums (issue #738): `both` (default) or `either`.
    seed_rule: String,
    /// Add a magnet link when a release has both a magnet and a torrent file
    /// (issue #725).
    prefer_magnet: bool,
    /// Consecutive retryable failures since the last success.
    consecutive_failures: i32,
    /// Until when the indexer is backed off and skipped, when set.
    backoff_until: Option<String>,
    enabled: bool,
    /// Use this indexer for RSS sync (issue #722).
    enable_rss: bool,
    /// Use this indexer for automatic searches: missing search, search on
    /// add and failed-download retry (issue #722).
    enable_automatic_search: bool,
    /// Use this indexer for interactive searches started by a user
    /// (issue #722).
    enable_interactive_search: bool,
    /// Use this indexer as a target for cross-seeding (issue #746).
    enable_cross_seed: bool,
    /// An indexer without tags serves every movie; one with tags serves the
    /// movies that share a tag (docs/04-database.md).
    tags: Vec<i32>,
    created_at: String,
}

fn default_kind() -> String {
    indexer::TORZNAB.to_owned()
}

fn default_priority() -> i32 {
    DEFAULT_PRIORITY
}

fn default_true() -> bool {
    true
}

fn default_period() -> String {
    db::indexer_usage::Period::Day.as_str().to_owned()
}

fn default_request_timeout() -> i32 {
    db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS
}

fn default_seed_rule() -> String {
    SeedRule::Both.as_str().to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewIndexer {
    name: String,
    /// `torznab`, `newznab` or `cardigann`. Defaults to `torznab`.
    #[serde(default = "default_kind")]
    kind: String,
    url: String,
    /// Stored encrypted and never returned. Not used by a `cardigann` indexer.
    #[serde(default)]
    api_key: String,
    /// The stored definition a `cardigann` indexer runs.
    #[serde(default)]
    definition_id: Option<String>,
    /// Definition setting values by name. Secret values are write-only; an
    /// absent secret on update keeps the stored one.
    #[serde(default)]
    settings: Option<HashMap<String, String>>,
    #[serde(default)]
    categories: Vec<i32>,
    #[serde(default)]
    tv_categories: Vec<i32>,
    #[serde(default = "default_priority")]
    priority: i32,
    /// The proxy for this indexer's traffic. Absent or null connects directly.
    proxy_id: Option<i32>,
    /// Minimum seconds between requests to this indexer (and a floor under
    /// every back-off wait). Defaults to 0 (no spacing or extra floor).
    #[serde(default)]
    minimum_delay_seconds: i32,
    /// Maximum queries per `queryLimitPeriod` (issue #724). Zero: no limit.
    #[serde(default)]
    query_limit: i32,
    /// `hour` or `day`. Defaults to `day` (issue #724).
    #[serde(default = "default_period")]
    query_limit_period: String,
    /// Maximum grabs per `grabLimitPeriod` (issue #724). Zero: no limit.
    #[serde(default)]
    grab_limit: i32,
    /// `hour` or `day`. Defaults to `day` (issue #724).
    #[serde(default = "default_period")]
    grab_limit_period: String,
    /// Request timeout in seconds, 1 to 300. Defaults to 30 (issue #724).
    #[serde(default = "default_request_timeout")]
    request_timeout_seconds: i32,
    /// Releases from this indexer with fewer seeders are rejected. Absent or
    /// null keeps the `search.minimum_seeders` setting; 0 turns the check
    /// off for this indexer.
    #[serde(default)]
    minimum_seeders: Option<i32>,
    /// Seed ratio goal sent to qBittorrent. Absent or null keeps the
    /// client's global rule.
    #[serde(default)]
    seed_ratio: Option<f64>,
    /// Seeding time goal in minutes sent to qBittorrent. Absent or null
    /// keeps the client's global rule.
    #[serde(default)]
    seed_time_minutes: Option<i32>,
    /// Seeding time goal in minutes for season packs, falling back to
    /// `seedTimeMinutes` when null.
    #[serde(default)]
    season_pack_seed_time_minutes: Option<i32>,
    /// How a seeding obligation combines ratio and seed time (issue #738):
    /// `both` (default) or `either`.
    #[serde(default = "default_seed_rule")]
    seed_rule: String,
    /// Add a magnet link when a release has both a magnet and a torrent file.
    /// Defaults to true.
    #[serde(default = "default_true")]
    prefer_magnet: bool,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_true")]
    enable_rss: bool,
    #[serde(default = "default_true")]
    enable_automatic_search: bool,
    #[serde(default = "default_true")]
    enable_interactive_search: bool,
    /// Use this indexer as a target for cross-seeding (issue #746).
    /// Defaults to false.
    #[serde(default)]
    enable_cross_seed: bool,
    #[serde(default)]
    tags: Vec<i32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerPatch {
    name: Option<String>,
    url: Option<String>,
    /// Absent keeps the stored key.
    api_key: Option<String>,
    /// Absent keeps the stored definition.
    definition_id: Option<String>,
    /// Replaces the definition settings. An absent secret keeps the stored
    /// one; an absent `settings` field keeps every stored setting.
    settings: Option<HashMap<String, String>>,
    categories: Option<Vec<i32>>,
    tv_categories: Option<Vec<i32>>,
    priority: Option<i32>,
    /// Absent keeps the stored choice; `null` clears the proxy.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    proxy_id: Option<Option<i32>>,
    minimum_delay_seconds: Option<i32>,
    query_limit: Option<i32>,
    query_limit_period: Option<String>,
    grab_limit: Option<i32>,
    grab_limit_period: Option<String>,
    request_timeout_seconds: Option<i32>,
    /// Absent keeps the stored minimum seeders; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    minimum_seeders: Option<Option<i32>>,
    /// Absent keeps the stored seed ratio; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<f64>, nullable = true)]
    seed_ratio: Option<Option<f64>>,
    /// Absent keeps the stored seed time; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    seed_time_minutes: Option<Option<i32>>,
    /// Absent keeps the stored season pack seed time; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    season_pack_seed_time_minutes: Option<Option<i32>>,
    /// `both` or `either` (issue #738). Absent keeps the stored rule.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    seed_rule: Option<Option<String>>,
    prefer_magnet: Option<bool>,
    enabled: Option<bool>,
    enable_rss: Option<bool>,
    enable_automatic_search: Option<bool>,
    enable_interactive_search: Option<bool>,
    /// Use this indexer as a target for cross-seeding (issue #746).
    enable_cross_seed: Option<bool>,
    /// Replaces the whole tag set.
    tags: Option<Vec<i32>>,
}

/// The indexer ids a bulk test or bulk delete acts on.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerIds {
    /// Ids of the indexers. Duplicates are ignored.
    ids: Vec<i32>,
}

/// Changes the same fields of several indexers at once. An absent field
/// keeps its stored value on every selected indexer.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerBulkPatch {
    /// Ids of the indexers to change. Duplicates are ignored.
    ids: Vec<i32>,
    enabled: Option<bool>,
    priority: Option<i32>,
    /// Absent keeps the stored proxy; `null` connects directly.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    proxy_id: Option<Option<i32>>,
    enable_rss: Option<bool>,
    enable_automatic_search: Option<bool>,
    enable_interactive_search: Option<bool>,
    /// Use this indexer as a target for cross-seeding (issue #746).
    enable_cross_seed: Option<bool>,
    query_limit: Option<i32>,
    query_limit_period: Option<String>,
    grab_limit: Option<i32>,
    grab_limit_period: Option<String>,
    request_timeout_seconds: Option<i32>,
    /// Absent keeps the stored value; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    minimum_seeders: Option<Option<i32>>,
    /// Absent keeps the stored value; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<f64>, nullable = true)]
    seed_ratio: Option<Option<f64>>,
    /// Absent keeps the stored value; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    seed_time_minutes: Option<Option<i32>>,
    /// Absent keeps the stored value; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    season_pack_seed_time_minutes: Option<Option<i32>>,
    /// `both` or `either` (issue #738). Absent keeps the stored rule.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    seed_rule: Option<Option<String>>,
    prefer_magnet: Option<bool>,
    /// Replaces the whole tag set. Cannot be combined with `addTags` or
    /// `removeTags`.
    tags: Option<Vec<i32>>,
    /// Tag ids added to every selected indexer.
    add_tags: Option<Vec<i32>>,
    /// Tag ids removed from every selected indexer. An id in both lists is
    /// removed.
    remove_tags: Option<Vec<i32>>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "indexers");
    Problem::internal()
}

async fn check_tags_for(state: &AppState, ids: &[i32], field: &str) -> Result<(), Problem> {
    for id in ids {
        if db::tags::find(&state.db, *id)
            .await
            .map_err(failed)?
            .is_none()
        {
            return Err(Problem::validation(field, "must be ids of existing tags"));
        }
    }
    Ok(())
}

fn indexer_changes(before: &Indexer, after: &Indexer) -> Changes {
    Changes::new()
        .field("name", &before.name, &after.name)
        .field("url", &before.url, &after.url)
        .field("definitionId", &before.definition_id, &after.definition_id)
        .field("settings", &before.settings, &after.settings)
        .field("categories", &before.categories, &after.categories)
        .field("tvCategories", &before.tv_categories, &after.tv_categories)
        .field("priority", before.priority, after.priority)
        .field("proxyId", before.proxy_id, after.proxy_id)
        .field(
            "minimumDelaySeconds",
            before.minimum_delay_seconds,
            after.minimum_delay_seconds,
        )
        .field("queryLimit", before.query_limit, after.query_limit)
        .field(
            "queryLimitPeriod",
            &before.query_limit_period,
            &after.query_limit_period,
        )
        .field("grabLimit", before.grab_limit, after.grab_limit)
        .field(
            "grabLimitPeriod",
            &before.grab_limit_period,
            &after.grab_limit_period,
        )
        .field(
            "requestTimeoutSeconds",
            before.request_timeout_seconds,
            after.request_timeout_seconds,
        )
        .field(
            "minimumSeeders",
            before.minimum_seeders,
            after.minimum_seeders,
        )
        .field("seedRatio", before.seed_ratio, after.seed_ratio)
        .field(
            "seedTimeMinutes",
            before.seed_time_minutes,
            after.seed_time_minutes,
        )
        .field(
            "seasonPackSeedTimeMinutes",
            before.season_pack_seed_time_minutes,
            after.season_pack_seed_time_minutes,
        )
        .field("seedRule", &before.seed_rule, &after.seed_rule)
        .field("preferMagnet", before.prefer_magnet, after.prefer_magnet)
        .field("enabled", before.enabled, after.enabled)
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
            "enableCrossSeed",
            before.enable_cross_seed,
            after.enable_cross_seed,
        )
        .field("tags", &before.tags, &after.tags)
}

fn indexer_error(error: IndexerError) -> Problem {
    match error {
        IndexerError::NotFound => Problem::not_found(),
        IndexerError::NameTaken => Problem::conflict("name_taken", "An indexer has this name"),
        IndexerError::UnknownTag => Problem::validation("tags", "must be ids of existing tags"),
        IndexerError::UnknownProxy => Problem::validation("proxyId", "must be an existing proxy"),
        IndexerError::Db(error) => failed(error),
    }
}

/// Tells an absent field (`None`) from a `null` one (`Some(None)`).
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn response_with_definition(
    state: &AppState,
    stored: Stored,
    definition: Option<&definitions::Definition>,
) -> Result<Indexer, Problem> {
    let model = stored.model;
    let definition_settings = if model.kind == indexer::CARDIGANN {
        definition
            .map(|definition| definition_indexers::public_settings(definition, &model.settings))
    } else {
        None
    };
    let readable =
        model.kind != indexer::CARDIGANN && crate::indexer_factory::api_key(state, &model).is_ok();
    Ok(Indexer {
        id: model.id,
        name: model.name,
        kind: model.kind.clone(),
        url: model.url,
        definition_id: model.definition_id,
        settings: definition_settings,
        has_api_key: readable,
        api_key_must_be_reentered: model.kind != indexer::CARDIGANN && !readable,
        categories: serde_json::from_value(model.categories).map_err(failed)?,
        tv_categories: serde_json::from_value(model.tv_categories).map_err(failed)?,
        priority: model.priority,
        proxy_id: model.proxy_id,
        minimum_delay_seconds: model.minimum_delay_seconds,
        query_limit: model.query_limit,
        query_limit_period: model.query_limit_period,
        grab_limit: model.grab_limit,
        grab_limit_period: model.grab_limit_period,
        request_timeout_seconds: model.request_timeout_seconds,
        minimum_seeders: model.minimum_seeders,
        seed_ratio: model.seed_ratio,
        seed_time_minutes: model.seed_time_minutes,
        season_pack_seed_time_minutes: model.season_pack_seed_time_minutes,
        seed_rule: model.seed_rule,
        prefer_magnet: model.prefer_magnet,
        consecutive_failures: model.consecutive_failures,
        backoff_until: model.backoff_until,
        enabled: model.enabled,
        enable_rss: model.enable_rss,
        enable_automatic_search: model.enable_automatic_search,
        enable_interactive_search: model.enable_interactive_search,
        enable_cross_seed: model.enable_cross_seed,
        tags: stored.tags,
        created_at: model.created_at,
    })
}

async fn response(state: &AppState, stored: Stored) -> Result<Indexer, Problem> {
    let definition = if stored.model.kind == indexer::CARDIGANN {
        match stored.model.definition_id.as_deref() {
            Some(id) => match db::definitions::find(&state.db, id).await {
                Ok(Some(row)) => definition_indexers::parse_definition_row(&row).ok(),
                Ok(None) => None,
                Err(error) => {
                    tracing::error!(%error, "indexer definition lookup");
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };
    response_with_definition(state, stored, definition.as_ref())
}

async fn load(db: &impl ConnectionTrait, id: i32) -> Result<Stored, Problem> {
    db::indexers::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

const CREATABLE_KINDS: &[&str] = &[indexer::TORZNAB, indexer::NEWZNAB, indexer::CARDIGANN];

fn supported_kinds() -> String {
    let kinds: Vec<String> = CREATABLE_KINDS
        .iter()
        .map(|kind| format!("`{kind}`"))
        .collect();
    match kinds.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("must be {} or {last}", rest.join(", ")),
        Some((last, _)) => format!("must be {last}"),
        None => "is not supported".to_owned(),
    }
}

/// The rules for a whole indexer; `api_key` is already encrypted.
async fn checked(
    state: &AppState,
    db: &impl ConnectionTrait,
    new: NewIndexer,
    api_key: String,
    previous: Option<&indexer_rows::Model>,
) -> Result<Values, Problem> {
    let name = new.name.trim().to_owned();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be empty"));
    }
    if !is_supported_kind(&new.kind) || !CREATABLE_KINDS.contains(&new.kind.as_str()) {
        return Err(Problem::validation("kind", &supported_kinds()));
    }
    let raw_url = new.url.trim().to_owned();
    if !(1..=50).contains(&new.priority) {
        return Err(Problem::validation("priority", "must be from 1 to 50"));
    }
    if new.categories.iter().any(|id| *id < 0) {
        return Err(Problem::validation("categories", "must not be negative"));
    }
    if new.tv_categories.iter().any(|id| *id < 0) {
        return Err(Problem::validation("tvCategories", "must not be negative"));
    }
    if !(0..=db::indexers::MAX_MINIMUM_DELAY_SECONDS).contains(&new.minimum_delay_seconds) {
        return Err(Problem::validation(
            "minimumDelaySeconds",
            &format!(
                "must be from 0 to {}",
                db::indexers::MAX_MINIMUM_DELAY_SECONDS
            ),
        ));
    }
    if !(0..=db::indexers::MAX_LIMIT_PER_WINDOW).contains(&new.query_limit) {
        return Err(Problem::validation(
            "queryLimit",
            &format!("must be from 0 to {}", db::indexers::MAX_LIMIT_PER_WINDOW),
        ));
    }
    if !(0..=db::indexers::MAX_LIMIT_PER_WINDOW).contains(&new.grab_limit) {
        return Err(Problem::validation(
            "grabLimit",
            &format!("must be from 0 to {}", db::indexers::MAX_LIMIT_PER_WINDOW),
        ));
    }
    let period = |field: &str, value: &str| {
        if db::indexer_usage::Period::parse(value).is_some() {
            Ok(value.to_owned())
        } else {
            Err(Problem::validation(field, "must be hour or day"))
        }
    };
    let query_limit_period = period("queryLimitPeriod", &new.query_limit_period)?;
    let grab_limit_period = period("grabLimitPeriod", &new.grab_limit_period)?;
    if !(1..=db::indexers::MAX_REQUEST_TIMEOUT_SECONDS).contains(&new.request_timeout_seconds) {
        return Err(Problem::validation(
            "requestTimeoutSeconds",
            &format!(
                "must be from 1 to {}",
                db::indexers::MAX_REQUEST_TIMEOUT_SECONDS
            ),
        ));
    }
    if let Some(minimum) = new.minimum_seeders
        && minimum < 0
    {
        return Err(Problem::validation(
            "minimumSeeders",
            "must not be negative",
        ));
    }
    if let Some(ratio) = new.seed_ratio
        && (!ratio.is_finite() || ratio < 0.0)
    {
        return Err(Problem::validation("seedRatio", "must be zero or more"));
    }
    let seed_ratio = new
        .seed_ratio
        .map(|ratio| if ratio == 0.0 { 0.0 } else { ratio });
    if new.seed_time_minutes.is_some_and(|minutes| minutes < 0) {
        return Err(Problem::validation(
            "seedTimeMinutes",
            "must not be negative",
        ));
    }
    if new
        .season_pack_seed_time_minutes
        .is_some_and(|minutes| minutes < 0)
    {
        return Err(Problem::validation(
            "seasonPackSeedTimeMinutes",
            "must not be negative",
        ));
    }
    if SeedRule::parse(&new.seed_rule).is_none() {
        return Err(Problem::validation("seedRule", "must be either or both"));
    }
    let (url, definition_id, settings) = if new.kind == indexer::CARDIGANN {
        let definition_id = new
            .definition_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                Problem::validation("definitionId", "must be set for a cardigann indexer")
            })?
            .to_owned();
        let metadata_only = previous.filter(|model| {
            model.kind == indexer::CARDIGANN
                && model.definition_id.as_deref() == Some(definition_id.as_str())
                && new.settings.is_none()
                && new.url.trim() == model.url.trim()
        });
        if let Some(model) = metadata_only {
            (
                model.url.clone(),
                Some(definition_id),
                model.settings.clone(),
            )
        } else {
            let definition = definition_indexers::require_definition(db, &definition_id).await?;
            let url = definition_indexers::resolve_base_url(&definition, &raw_url)
                .map_err(|message| Problem::validation("url", &message))?;
            if let Err(error) = check_url_text(&url) {
                return Err(Problem::validation("url", &error.to_string()));
            }
            let same_definition = previous.filter(|model| {
                model.kind == indexer::CARDIGANN
                    && model.definition_id.as_deref() == Some(definition_id.as_str())
            });
            let settings = match &new.settings {
                Some(input) => {
                    let existing = same_definition
                        .map(|model| model.settings.clone())
                        .unwrap_or_else(|| json!({}));
                    definition_indexers::validate_and_store_settings(
                        &definition,
                        input,
                        &existing,
                        &state.secrets,
                    )?
                }
                None => match same_definition {
                    Some(model) => model.settings.clone(),
                    None => definition_indexers::validate_and_store_settings(
                        &definition,
                        &HashMap::new(),
                        &json!({}),
                        &state.secrets,
                    )?,
                },
            };
            (url, Some(definition_id), settings)
        }
    } else {
        if new
            .definition_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            return Err(Problem::validation(
                "definitionId",
                "is only valid for a cardigann indexer",
            ));
        }
        if new
            .settings
            .as_ref()
            .is_some_and(|settings| !settings.is_empty())
        {
            return Err(Problem::validation(
                "settings",
                "is only valid for a cardigann indexer",
            ));
        }
        if let Err(error) = check_url_text(&raw_url) {
            return Err(Problem::validation("url", &error.to_string()));
        }
        (raw_url, None, json!({}))
    };
    Ok(Values {
        name,
        kind: new.kind,
        url,
        api_key,
        categories: json!(new.categories),
        tv_categories: json!(new.tv_categories),
        priority: new.priority,
        proxy_id: new.proxy_id,
        minimum_delay_seconds: new.minimum_delay_seconds,
        query_limit: new.query_limit,
        query_limit_period,
        grab_limit: new.grab_limit,
        grab_limit_period,
        request_timeout_seconds: new.request_timeout_seconds,
        minimum_seeders: new.minimum_seeders,
        seed_ratio,
        seed_time_minutes: new.seed_time_minutes,
        season_pack_seed_time_minutes: new.season_pack_seed_time_minutes,
        seed_rule: new.seed_rule,
        prefer_magnet: new.prefer_magnet,
        definition_id,
        settings,
        enabled: new.enabled,
        enable_rss: new.enable_rss,
        enable_automatic_search: new.enable_automatic_search,
        enable_interactive_search: new.enable_interactive_search,
        enable_cross_seed: new.enable_cross_seed,
        tags: new.tags,
    })
}

fn encrypted(state: &AppState, key: &str, field: &str) -> Result<String, Problem> {
    let key = key.trim();
    if key.is_empty() {
        return Err(Problem::validation(field, "must not be empty"));
    }
    Ok(encrypt(&state.secrets, &Secret::new(key)))
}

/// Every indexer, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/indexers",
    tag = "indexers",
    responses(
        (status = 200, description = "The indexers", body = Vec<Indexer>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_indexers(
    _: Require<IndexersRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Indexer>>, Problem> {
    let stored = db::indexers::list(&state.db).await.map_err(failed)?;
    let rows = db::definitions::list(&state.db).await.map_err(failed)?;
    let rows_by_id: HashMap<String, db::entities::definitions::Model> = rows
        .into_iter()
        .map(|row| (row.definition_id.clone(), row))
        .collect();
    let mut parsed: HashMap<String, Option<definitions::Definition>> = HashMap::new();
    let mut items = Vec::with_capacity(stored.len());
    for stored in stored {
        let definition = if stored.model.kind == indexer::CARDIGANN {
            match stored.model.definition_id.as_deref() {
                Some(id) => {
                    if !parsed.contains_key(id) {
                        let parsed_definition = rows_by_id
                            .get(id)
                            .and_then(|row| definition_indexers::parse_definition_row(row).ok());
                        parsed.insert(id.to_owned(), parsed_definition);
                    }
                    parsed.get(id).and_then(|entry| entry.as_ref())
                }
                None => None,
            }
        } else {
            None
        };
        items.push(response_with_definition(&state, stored, definition)?);
    }
    Ok(Json(items))
}

/// One indexer.
#[utoipa::path(
    get,
    path = "/api/v1/indexers/{id}",
    tag = "indexers",
    params(("id" = i32, Path, description = "Indexer id")),
    responses(
        (status = 200, description = "The indexer", body = Indexer),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
    )
)]
pub async fn get_indexer(
    _: Require<IndexersRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Indexer>, Problem> {
    let stored = load(&state.db, id).await?;
    response(&state, stored).await.map(Json)
}

/// Adds an indexer. The key is stored encrypted.
#[utoipa::path(
    post,
    path = "/api/v1/indexers",
    tag = "indexers",
    request_body = NewIndexer,
    responses(
        (status = 201, description = "The new indexer", body = Indexer),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_indexer(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewIndexer>,
) -> Result<(StatusCode, Json<Indexer>), Problem> {
    let api_key = if body.kind == indexer::CARDIGANN {
        if !body.api_key.trim().is_empty() {
            return Err(Problem::validation(
                "apiKey",
                "is not used by a cardigann indexer",
            ));
        }
        String::new()
    } else {
        encrypted(&state, &body.api_key, "apiKey")?
    };
    let values = checked(&state, &state.db, body, api_key, None).await?;
    let created = db::indexers::create(&state.db, values)
        .await
        .map_err(indexer_error)?;
    let event = Event::new("indexer.created")
        .target("indexer", created.model.id)
        .data(json!({
            "name": created.model.name,
            "kind": created.model.kind,
            "definitionId": created.model.definition_id,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let body = response(&state, created).await?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// Changes an indexer. A request without `apiKey` keeps the stored key.
#[utoipa::path(
    patch,
    path = "/api/v1/indexers/{id}",
    tag = "indexers",
    params(("id" = i32, Path, description = "Indexer id")),
    request_body = IndexerPatch,
    responses(
        (status = 200, description = "The changed indexer", body = Indexer),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_indexer(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<IndexerPatch>,
) -> Result<Json<Indexer>, Problem> {
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<(Stored, Stored, bool), Problem> = async {
        let current = load(&txn, id).await?;
        let key_changed = body.api_key.is_some() && current.model.kind != indexer::CARDIGANN;
        let api_key = match &body.api_key {
            Some(key) if current.model.kind == indexer::CARDIGANN => {
                if !key.trim().is_empty() {
                    return Err(Problem::validation(
                        "apiKey",
                        "is not used by a cardigann indexer",
                    ));
                }
                current.model.api_key.clone()
            }
            Some(key) => encrypted(&state, key, "apiKey")?,
            None => current.model.api_key.clone(),
        };
        let categories = match body.categories {
            Some(categories) => categories,
            None => serde_json::from_value(current.model.categories.clone()).map_err(failed)?,
        };
        let tv_categories = match body.tv_categories {
            Some(categories) => categories,
            None => serde_json::from_value(current.model.tv_categories.clone()).map_err(failed)?,
        };
        let seed_rule = match &body.seed_rule {
            None => current.model.seed_rule.clone(),
            Some(Some(rule)) => rule.clone(),
            Some(None) => return Err(Problem::validation("seedRule", "must not be null")),
        };
        let merged = NewIndexer {
            name: body.name.unwrap_or_else(|| current.model.name.clone()),
            kind: current.model.kind.clone(),
            url: body.url.unwrap_or_else(|| current.model.url.clone()),
            api_key: String::new(),
            definition_id: match body.definition_id {
                Some(definition_id) => Some(definition_id),
                None => current.model.definition_id.clone(),
            },
            settings: body.settings.clone(),
            categories,
            tv_categories,
            priority: body.priority.unwrap_or(current.model.priority),
            proxy_id: body.proxy_id.unwrap_or(current.model.proxy_id),
            minimum_delay_seconds: body
                .minimum_delay_seconds
                .unwrap_or(current.model.minimum_delay_seconds),
            query_limit: body.query_limit.unwrap_or(current.model.query_limit),
            query_limit_period: body
                .query_limit_period
                .unwrap_or_else(|| current.model.query_limit_period.clone()),
            grab_limit: body.grab_limit.unwrap_or(current.model.grab_limit),
            grab_limit_period: body
                .grab_limit_period
                .unwrap_or_else(|| current.model.grab_limit_period.clone()),
            request_timeout_seconds: body
                .request_timeout_seconds
                .unwrap_or(current.model.request_timeout_seconds),
            minimum_seeders: body
                .minimum_seeders
                .unwrap_or(current.model.minimum_seeders),
            seed_ratio: body.seed_ratio.unwrap_or(current.model.seed_ratio),
            seed_time_minutes: body
                .seed_time_minutes
                .unwrap_or(current.model.seed_time_minutes),
            season_pack_seed_time_minutes: body
                .season_pack_seed_time_minutes
                .unwrap_or(current.model.season_pack_seed_time_minutes),
            seed_rule,
            prefer_magnet: body.prefer_magnet.unwrap_or(current.model.prefer_magnet),
            enabled: body.enabled.unwrap_or(current.model.enabled),
            enable_rss: body.enable_rss.unwrap_or(current.model.enable_rss),
            enable_automatic_search: body
                .enable_automatic_search
                .unwrap_or(current.model.enable_automatic_search),
            enable_interactive_search: body
                .enable_interactive_search
                .unwrap_or(current.model.enable_interactive_search),
            enable_cross_seed: body
                .enable_cross_seed
                .unwrap_or(current.model.enable_cross_seed),
            tags: body.tags.unwrap_or_else(|| current.tags.clone()),
        };
        let values = checked(&state, &txn, merged, api_key, Some(&current.model)).await?;
        let updated = db::indexers::update_in(&txn, id, values)
            .await
            .map_err(indexer_error)?;
        Ok((current, updated, key_changed))
    }
    .await;
    let (current, updated, key_changed) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback indexer update");
            }
            return Err(problem);
        }
    };
    if current.model.url != updated.model.url
        || current.model.kind != updated.model.kind
        || key_changed
        || current.model.definition_id != updated.model.definition_id
        || current.model.settings != updated.model.settings
    {
        state.indexer_caps.invalidate(id);
    }
    if current.model.query_limit_period != updated.model.query_limit_period {
        state
            .indexer_limits
            .reset(id, db::indexer_usage::Kind::Query);
        db::indexer_usage::remove(&state.db, id, db::indexer_usage::Kind::Query)
            .await
            .map_err(failed)?;
    }
    if current.model.grab_limit_period != updated.model.grab_limit_period {
        state
            .indexer_limits
            .reset(id, db::indexer_usage::Kind::Grab);
        db::indexer_usage::remove(&state.db, id, db::indexer_usage::Kind::Grab)
            .await
            .map_err(failed)?;
    }
    let before = response(&state, current.clone()).await?;
    let after = response(&state, updated.clone()).await?;
    let mut changes = indexer_changes(&before, &after);
    if key_changed {
        changes = changes.secret("apiKey");
    }
    if definition_indexers::secret_settings_changed(
        &current.model.settings,
        &updated.model.settings,
        before.settings.as_ref(),
        after.settings.as_ref(),
    ) {
        changes = changes.secret("secretSettings");
    }
    let event = Event::new("indexer.updated")
        .target("indexer", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes an indexer.
#[utoipa::path(
    delete,
    path = "/api/v1/indexers/{id}",
    tag = "indexers",
    params(("id" = i32, Path, description = "Indexer id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
    )
)]
pub async fn delete_indexer(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load(&state.db, id).await?;
    db::indexers::delete(&state.db, id)
        .await
        .map_err(indexer_error)?;
    state.indexer_caps.invalidate(id);
    state.indexer_limits.remove(id);
    let event = Event::new("indexer.deleted")
        .target("indexer", id)
        .data(json!({ "name": current.model.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Changes the same fields of several indexers in one transaction. An
/// unknown id, unknown tag or unknown proxy refuses the whole request and
/// changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/indexers/bulk-edit",
    tag = "indexers",
    request_body = IndexerBulkPatch,
    responses(
        (status = 200, description = "The changed indexers, in the order of `ids`", body = Vec<Indexer>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_update_indexers(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<IndexerBulkPatch>,
) -> Result<Json<Vec<Indexer>>, Problem> {
    let ids = crate::movies::checked_bulk_delete_ids(&body.ids, "indexer")?;
    let add_tags = body.add_tags.clone().unwrap_or_default();
    let remove_tags = body.remove_tags.clone().unwrap_or_default();
    if body.tags.is_some() && (!add_tags.is_empty() || !remove_tags.is_empty()) {
        return Err(Problem::validation(
            "tags",
            "cannot be combined with `addTags` or `removeTags`",
        ));
    }
    if let Some(priority) = body.priority
        && !(1..=50).contains(&priority)
    {
        return Err(Problem::validation("priority", "must be from 1 to 50"));
    }
    if let Some(tags) = &body.tags {
        check_tags_for(&state, tags, "tags").await?;
    }
    if !add_tags.is_empty() {
        check_tags_for(&state, &add_tags, "addTags").await?;
    }
    if !remove_tags.is_empty() {
        check_tags_for(&state, &remove_tags, "removeTags").await?;
    }
    if let Some(Some(proxy_id)) = body.proxy_id
        && db::proxies::find(&state.db, proxy_id)
            .await
            .map_err(failed)?
            .is_none()
    {
        return Err(Problem::validation("proxyId", "must be an existing proxy"));
    }
    let seed_rule = match &body.seed_rule {
        None => None,
        Some(Some(rule)) => Some(rule.clone()),
        Some(None) => return Err(Problem::validation("seedRule", "must not be null")),
    };
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<Vec<(Stored, Stored)>, Problem> = async {
        let mut pairs = Vec::with_capacity(ids.len());
        for id in &ids {
            let current = load(&txn, *id).await?;
            let tags = if let Some(tags) = &body.tags {
                tags.clone()
            } else if !add_tags.is_empty() || !remove_tags.is_empty() {
                let mut kept: Vec<i32> = current
                    .tags
                    .iter()
                    .copied()
                    .filter(|tag| !remove_tags.contains(tag))
                    .collect();
                for tag in &add_tags {
                    if !remove_tags.contains(tag) && !kept.contains(tag) {
                        kept.push(*tag);
                    }
                }
                kept
            } else {
                current.tags.clone()
            };
            let merged = NewIndexer {
                name: current.model.name.clone(),
                kind: current.model.kind.clone(),
                url: current.model.url.clone(),
                api_key: String::new(),
                definition_id: current.model.definition_id.clone(),
                settings: None,
                categories: serde_json::from_value(current.model.categories.clone())
                    .map_err(failed)?,
                tv_categories: serde_json::from_value(current.model.tv_categories.clone())
                    .map_err(failed)?,
                priority: body.priority.unwrap_or(current.model.priority),
                proxy_id: body.proxy_id.unwrap_or(current.model.proxy_id),
                minimum_delay_seconds: current.model.minimum_delay_seconds,
                query_limit: body.query_limit.unwrap_or(current.model.query_limit),
                query_limit_period: body
                    .query_limit_period
                    .clone()
                    .unwrap_or_else(|| current.model.query_limit_period.clone()),
                grab_limit: body.grab_limit.unwrap_or(current.model.grab_limit),
                grab_limit_period: body
                    .grab_limit_period
                    .clone()
                    .unwrap_or_else(|| current.model.grab_limit_period.clone()),
                request_timeout_seconds: body
                    .request_timeout_seconds
                    .unwrap_or(current.model.request_timeout_seconds),
                minimum_seeders: body
                    .minimum_seeders
                    .unwrap_or(current.model.minimum_seeders),
                seed_ratio: body.seed_ratio.unwrap_or(current.model.seed_ratio),
                seed_time_minutes: body
                    .seed_time_minutes
                    .unwrap_or(current.model.seed_time_minutes),
                season_pack_seed_time_minutes: body
                    .season_pack_seed_time_minutes
                    .unwrap_or(current.model.season_pack_seed_time_minutes),
                seed_rule: seed_rule
                    .clone()
                    .unwrap_or_else(|| current.model.seed_rule.clone()),
                prefer_magnet: body.prefer_magnet.unwrap_or(current.model.prefer_magnet),
                enabled: body.enabled.unwrap_or(current.model.enabled),
                enable_rss: body.enable_rss.unwrap_or(current.model.enable_rss),
                enable_automatic_search: body
                    .enable_automatic_search
                    .unwrap_or(current.model.enable_automatic_search),
                enable_interactive_search: body
                    .enable_interactive_search
                    .unwrap_or(current.model.enable_interactive_search),
                enable_cross_seed: body
                    .enable_cross_seed
                    .unwrap_or(current.model.enable_cross_seed),
                tags,
            };
            let values = checked(
                &state,
                &txn,
                merged,
                current.model.api_key.clone(),
                Some(&current.model),
            )
            .await?;
            let updated = db::indexers::update_in(&txn, *id, values)
                .await
                .map_err(indexer_error)?;
            pairs.push((current, updated));
        }
        Ok(pairs)
    }
    .await;
    let pairs = match result {
        Ok(pairs) => {
            txn.commit().await.map_err(failed)?;
            pairs
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback indexer bulk update");
            }
            return Err(problem);
        }
    };
    let actor = Actor::of(&state, &caller).await;
    let mut changed = Vec::with_capacity(pairs.len());
    for (current, updated) in pairs {
        if current.model.url != updated.model.url
            || current.model.definition_id != updated.model.definition_id
            || current.model.settings != updated.model.settings
        {
            state.indexer_caps.invalidate(updated.model.id);
        }
        if current.model.query_limit_period != updated.model.query_limit_period {
            state
                .indexer_limits
                .reset(updated.model.id, db::indexer_usage::Kind::Query);
            db::indexer_usage::remove(&state.db, updated.model.id, db::indexer_usage::Kind::Query)
                .await
                .map_err(failed)?;
        }
        if current.model.grab_limit_period != updated.model.grab_limit_period {
            state
                .indexer_limits
                .reset(updated.model.id, db::indexer_usage::Kind::Grab);
            db::indexer_usage::remove(&state.db, updated.model.id, db::indexer_usage::Kind::Grab)
                .await
                .map_err(failed)?;
        }
        let before = response(&state, current).await?;
        let after = response(&state, updated).await?;
        let data = indexer_changes(&before, &after).into_data();
        if data.as_object().is_some_and(|object| object.is_empty()) {
            changed.push(after);
            continue;
        }
        let event = Event::new("indexer.updated")
            .target("indexer", after.id)
            .data(data);
        record(&state, &actor, &ip, event).await;
        changed.push(after);
    }
    Ok(Json(changed))
}

/// One indexer deleted by a bulk delete.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerDeleted {
    id: i32,
    name: String,
}

/// Deletes several indexers in one transaction. An unknown id refuses the
/// whole request and deletes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/indexers/bulk-delete",
    tag = "indexers",
    request_body = IndexerIds,
    responses(
        (status = 200, description = "The deleted indexers, in the order of `ids`", body = Vec<IndexerDeleted>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_delete_indexers(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<IndexerIds>,
) -> Result<Json<Vec<IndexerDeleted>>, Problem> {
    let ids = crate::movies::checked_bulk_delete_ids(&body.ids, "indexer")?;
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<Vec<IndexerDeleted>, Problem> = async {
        let mut deleted = Vec::with_capacity(ids.len());
        for id in &ids {
            let current = load(&txn, *id).await?;
            db::indexers::delete_in(&txn, *id)
                .await
                .map_err(indexer_error)?;
            deleted.push(IndexerDeleted {
                id: *id,
                name: current.model.name,
            });
        }
        Ok(deleted)
    }
    .await;
    let deleted = match result {
        Ok(deleted) => {
            txn.commit().await.map_err(failed)?;
            deleted
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback indexer bulk delete");
            }
            return Err(problem);
        }
    };
    let actor = Actor::of(&state, &caller).await;
    let mut reply = Vec::with_capacity(deleted.len());
    for indexer in deleted {
        state.indexer_caps.invalidate(indexer.id);
        state.indexer_limits.remove(indexer.id);
        let event = Event::new("indexer.deleted")
            .target("indexer", indexer.id)
            .data(json!({ "name": &indexer.name }));
        record(&state, &actor, &ip, event).await;
        reply.push(indexer);
    }
    Ok(Json(reply))
}

/// What the test learned about the indexer.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerTestResult {
    /// The indexer advertises movie search.
    movie_search: bool,
    /// The indexer advertises TV search.
    tv_search: bool,
    /// The indexer advertises plain text search.
    text_search: bool,
    /// Movie search accepts an IMDb id.
    imdb_id: bool,
    /// Movie search accepts a TMDB id.
    tmdb_id: bool,
    /// TV search accepts a TVDB id.
    tvdb_id: bool,
    categories: Vec<IndexerTestCategory>,
}

#[derive(Serialize, ToSchema)]
pub struct IndexerTestCategory {
    id: u32,
    name: String,
}

fn test_problem(code: &'static str, title: &'static str, error: impl std::fmt::Display) -> Problem {
    tracing::warn!(%error, "indexer test");
    let mut problem = Problem::new(StatusCode::BAD_GATEWAY, code, title);
    problem.detail = Some(error.to_string());
    problem
}

fn test_error(error: CoreIndexerError) -> Problem {
    let (code, title) = match &error {
        CoreIndexerError::ApiKey => (
            "indexer_api_key_rejected",
            "The indexer refused the API key",
        ),
        CoreIndexerError::RateLimited { .. } => (
            "indexer_rate_limited",
            "The indexer is rate limiting this server",
        ),
        CoreIndexerError::Url(_)
        | CoreIndexerError::Indexer { .. }
        | CoreIndexerError::HttpStatus { .. }
        | CoreIndexerError::Unsupported(_)
        | CoreIndexerError::Definition(_)
        | CoreIndexerError::Unavailable(_) => {
            ("indexer_unavailable", "The indexer is not available")
        }
    };
    test_problem(code, title, error)
}

/// Reads the capabilities of the saved indexer and asks it for one item, so
/// a wrong API key is found even when `caps` is open. A test is an explicit
/// request, so it runs even while the indexer is backed off (issue #336);
/// its outcome is recorded like a search: a success clears the back-off,
/// a retryable failure extends it.
#[utoipa::path(
    post,
    path = "/api/v1/indexers/{id}/test",
    tag = "indexers",
    params(("id" = i32, Path, description = "Indexer id")),
    responses(
        (status = 200, description = "The indexer answers", body = IndexerTestResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such indexer", body = Problem),
        (status = 409, description = "The stored API key cannot be read", body = Problem),
        (status = 429, description = "The indexer query limit is reached", body = Problem),
        (status = 502, description = "The indexer refused the key or did not answer", body = Problem),
    )
)]
pub async fn test_indexer(
    _: Require<IndexersManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<IndexerTestResult>, Problem> {
    run_test(&state, id).await.map(Json)
}

async fn run_test(state: &AppState, id: i32) -> Result<IndexerTestResult, Problem> {
    let model = load(&state.db, id).await?.model;
    let key = if model.kind == indexer::CARDIGANN {
        let definition_id = model.definition_id.as_deref().ok_or_else(|| {
            Problem::validation("definitionId", "must be set for a cardigann indexer")
        })?;
        let definition = definition_indexers::require_definition(&state.db, definition_id).await?;
        definition_indexers::validate_stored_settings(
            &definition,
            &model.settings,
            &state.secrets,
        )?;
        String::new()
    } else {
        crate::indexer_factory::api_key(state, &model)
            .map_err(|_| {
                Problem::conflict(
                    "indexer_api_key_unreadable",
                    "The stored API key cannot be read; enter it again",
                )
            })?
            .expose()
            .to_owned()
    };
    let indexer_id = model.id;
    let factory = IndexerFactory::new(state, &[&model]).await;
    let client = match factory.build(state, &model, &key) {
        Ok(client) => client,
        Err(BuildError::Proxy(problem)) => return Err(problem),
        Err(error) => {
            return Err(test_error(CoreIndexerError::Unsupported(error.message())));
        }
    };
    if let Some(limit) = crate::indexer_limits::reserve_query(state, &model) {
        let mut problem = Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "indexer_query_limit",
            "The indexer query limit is reached",
        );
        problem.detail = Some(limit.message);
        return Err(problem);
    }
    let client = crate::indexer_history::recorded_client(
        state.indexer_history.clone(),
        client,
        indexer_id,
        model.name.clone(),
        db::indexer_history::Source::Test,
    );
    state.indexer_caps.invalidate(id);
    let tested = client.test().await;
    state.indexer_caps.invalidate(id);
    let caps = match tested {
        Ok(caps) => caps,
        Err(error) => {
            let failure = IndexerFailure::from_indexer(&error);
            record_failure(state, indexer_id, &failure).await;
            return Err(test_error(error));
        }
    };
    record_success(state, indexer_id).await;
    let movie = caps.movie_search.as_ref();
    let tv = caps.tv_search.as_ref();
    Ok(IndexerTestResult {
        movie_search: movie.is_some(),
        tv_search: tv.is_some(),
        text_search: caps.search.is_some(),
        imdb_id: movie.is_some_and(|mode| mode.supports("imdbid")),
        tmdb_id: movie.is_some_and(|mode| mode.supports("tmdbid")),
        tvdb_id: tv.is_some_and(|mode| mode.supports("tvdbid")),
        categories: caps
            .categories
            .into_iter()
            .map(|c| IndexerTestCategory {
                id: c.id,
                name: c.name,
            })
            .collect(),
    })
}

/// The outcome of one indexer in a bulk test. A failed row keeps its own
/// problem; the other rows still return their results.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerTestOutcome {
    id: i32,
    /// Present when the indexer answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<IndexerTestResult>,
    /// Present when the test failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<Problem>,
}

/// Tests several indexers one after another, so every request waits for the
/// indexer's own minimum delay. A failure in one row does not stop the
/// others.
#[utoipa::path(
    post,
    path = "/api/v1/indexers/test",
    tag = "indexers",
    request_body = IndexerIds,
    responses(
        (status = 200, description = "One outcome per indexer, in the order of `ids`", body = Vec<IndexerTestOutcome>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn test_indexers(
    _: Require<IndexersManage>,
    State(state): State<AppState>,
    Json(body): Json<IndexerIds>,
) -> Result<Json<Vec<IndexerTestOutcome>>, Problem> {
    let ids = crate::movies::checked_bulk_delete_ids(&body.ids, "indexer")?;
    let mut outcomes = Vec::with_capacity(ids.len());
    for id in ids {
        let (result, problem) = match run_test(&state, id).await {
            Ok(result) => (Some(result), None),
            Err(problem) => (None, Some(problem)),
        };
        outcomes.push(IndexerTestOutcome {
            id,
            result,
            problem,
        });
    }
    Ok(Json(outcomes))
}
