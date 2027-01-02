//! Indexers and their tags (docs/04-database.md, "Integration tables"). The
//! API key arrives and leaves encrypted: this module never sees plain text.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, TransactionTrait, sea_query::Expr,
};

use crate::entities::{indexer_tags, indexers};

/// An indexer with the ids of its tags, sorted.
#[derive(Debug, Clone, PartialEq)]
pub struct Indexer {
    pub model: indexers::Model,
    pub tags: Vec<i32>,
}

/// What a caller sets on an indexer.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub kind: String,
    pub url: String,
    /// The encrypted key, as `secret::encrypt` returns it. Empty means no
    /// key is set yet, as for an indexer imported without one.
    pub api_key: String,
    pub categories: serde_json::Value,
    /// Torznab categories for shows. Empty means not searched for shows.
    pub tv_categories: serde_json::Value,
    pub priority: i32,
    /// The proxy for this indexer's traffic, or `None` to connect directly.
    pub proxy_id: Option<i32>,
    pub enabled: bool,
    /// Use this indexer for RSS sync (issue #722).
    pub enable_rss: bool,
    /// Use this indexer for automatic searches (issue #722).
    pub enable_automatic_search: bool,
    /// Use this indexer for interactive searches (issue #722).
    pub enable_interactive_search: bool,
    /// Use this indexer as a target for cross-seeding (issue #746). Off by
    /// default.
    pub enable_cross_seed: bool,
    /// Minimum seconds between requests to this indexer, and floor under
    /// every back-off wait (issue #336). The API validates the range;
    /// imports pass 0.
    pub minimum_delay_seconds: i32,
    /// Maximum queries per `query_limit_period` (issue #724). Zero: no limit.
    pub query_limit: i32,
    /// The window of `query_limit`: `hour` or `day` (issue #724).
    pub query_limit_period: String,
    /// Maximum grabs per `grab_limit_period` (issue #724). Zero: no limit.
    pub grab_limit: i32,
    /// The window of `grab_limit`: `hour` or `day` (issue #724).
    pub grab_limit_period: String,
    /// Request timeout in seconds for every request to this indexer
    /// (issue #724).
    pub request_timeout_seconds: i32,
    /// Releases from this indexer with fewer seeders are rejected (issue
    /// #725). Null keeps the global minimum seeders setting.
    pub minimum_seeders: Option<i32>,
    /// Seed ratio goal sent to the client when it adds a torrent from this
    /// indexer (issue #725). Null keeps the client's global rule.
    pub seed_ratio: Option<f64>,
    /// Seeding time goal in minutes (issue #725). Null keeps the client's
    /// global rule.
    pub seed_time_minutes: Option<i32>,
    /// Seeding time goal in minutes for season packs (issue #725).
    pub season_pack_seed_time_minutes: Option<i32>,
    /// Whether the ratio or the seed time alone satisfies a seeding
    /// obligation, or both are required (issue #738). `either` or `both`.
    pub seed_rule: String,
    /// Add a magnet link when the release has both a magnet and a torrent
    /// file (issue #725).
    pub prefer_magnet: bool,
    /// The stored Cardigann definition this indexer runs (issue #713). Null
    /// for Torznab, Newznab and coded tracker indexers.
    pub definition_id: Option<String>,
    /// Definition settings as a JSON object. Secret values are `v1:...`
    /// ciphertext; the repository refuses values that are not strings.
    pub settings: serde_json::Value,
    pub tags: Vec<i32>,
}

// Manual `Debug`: the derived one would print the stored API key (ADR 0011).
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("api_key", &crate::secret::REDACTED)
            .field("categories", &self.categories)
            .field("tv_categories", &self.tv_categories)
            .field("priority", &self.priority)
            .field("proxy_id", &self.proxy_id)
            .field("enabled", &self.enabled)
            .field("enable_rss", &self.enable_rss)
            .field("enable_automatic_search", &self.enable_automatic_search)
            .field("enable_interactive_search", &self.enable_interactive_search)
            .field("enable_cross_seed", &self.enable_cross_seed)
            .field("minimum_delay_seconds", &self.minimum_delay_seconds)
            .field("query_limit", &self.query_limit)
            .field("query_limit_period", &self.query_limit_period)
            .field("grab_limit", &self.grab_limit)
            .field("grab_limit_period", &self.grab_limit_period)
            .field("request_timeout_seconds", &self.request_timeout_seconds)
            .field("minimum_seeders", &self.minimum_seeders)
            .field("seed_ratio", &self.seed_ratio)
            .field("seed_time_minutes", &self.seed_time_minutes)
            .field(
                "season_pack_seed_time_minutes",
                &self.season_pack_seed_time_minutes,
            )
            .field("seed_rule", &self.seed_rule)
            .field("prefer_magnet", &self.prefer_magnet)
            .field("definition_id", &self.definition_id)
            .field("settings", &crate::secret::REDACTED)
            .field("tags", &self.tags)
            .finish()
    }
}

/// What Unseenarr is asking an indexer for (issue #722). Each kind has its
/// own switch on the indexer; the overall `enabled` switch still gates all
/// of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Rss,
    Automatic,
    Interactive,
}

impl SearchKind {
    /// Whether `model` may be used for this kind of request.
    pub fn allowed(self, model: &indexers::Model) -> bool {
        model.enabled
            && match self {
                Self::Rss => model.enable_rss,
                Self::Automatic => model.enable_automatic_search,
                Self::Interactive => model.enable_interactive_search,
            }
    }
}

#[derive(Debug)]
pub enum IndexerError {
    NotFound,
    NameTaken,
    /// A tag id does not exist.
    UnknownTag,
    /// A proxy id does not exist.
    UnknownProxy,
    Db(DbErr),
}

impl From<DbErr> for IndexerError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::UnknownTag,
            _ => Self::Db(error),
        }
    }
}

fn write_error(error: DbErr) -> IndexerError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => IndexerError::NameTaken,
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => IndexerError::UnknownProxy,
        _ => IndexerError::Db(error),
    }
}

/// Every indexer, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Indexer>, DbErr> {
    let models = indexers::Entity::find()
        .order_by_asc(indexers::Column::Name)
        .all(db)
        .await?;
    let mut tags: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in indexer_tags::Entity::find()
        .order_by_asc(indexer_tags::Column::TagId)
        .all(db)
        .await?
    {
        tags.entry(link.indexer_id).or_default().push(link.tag_id);
    }
    Ok(models
        .into_iter()
        .map(|model| Indexer {
            tags: tags.remove(&model.id).unwrap_or_default(),
            model,
        })
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<Indexer>, DbErr> {
    let Some(model) = indexers::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    let tags = tags_of(db, id).await?;
    Ok(Some(Indexer { model, tags }))
}

async fn tags_of(db: &impl ConnectionTrait, id: i32) -> Result<Vec<i32>, DbErr> {
    Ok(indexer_tags::Entity::find()
        .filter(indexer_tags::Column::IndexerId.eq(id))
        .order_by_asc(indexer_tags::Column::TagId)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

async fn set_tags(txn: &impl ConnectionTrait, id: i32, tags: &[i32]) -> Result<(), IndexerError> {
    indexer_tags::Entity::delete_many()
        .filter(indexer_tags::Column::IndexerId.eq(id))
        .exec(txn)
        .await?;
    let mut unique = tags.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for tag_id in unique {
        indexer_tags::ActiveModel {
            indexer_id: Set(id),
            tag_id: Set(tag_id),
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

/// Refuses a plain-text key at the write boundary (ADR 0011). An empty key
/// is the unset sentinel for an imported indexer that has no key yet. The
/// error names only the field, never the value.
fn check_api_key(api_key: &str) -> Result<(), DbErr> {
    if api_key.is_empty() || crate::secret::is_ciphertext(api_key) {
        Ok(())
    } else {
        Err(DbErr::Custom("indexer api_key is not encrypted".into()))
    }
}

/// Settings are a JSON object whose values are strings. Secret values are
/// ciphertext by the time they reach this module (ADR 0011).
fn check_settings(settings: &serde_json::Value) -> Result<(), DbErr> {
    let Some(map) = settings.as_object() else {
        return Err(DbErr::Custom(
            "indexer settings must be a JSON object of strings".into(),
        ));
    };
    for (name, value) in map {
        let Some(value) = value.as_str() else {
            return Err(DbErr::Custom(
                "indexer settings must be a JSON object of strings".into(),
            ));
        };
        if unseenarr_core::secret::is_secret_name(name)
            && !value.is_empty()
            && !crate::secret::is_ciphertext(value)
        {
            return Err(DbErr::Custom(format!(
                "indexer setting `{name}` is not encrypted"
            )));
        }
    }
    Ok(())
}

pub async fn create(db: &DatabaseConnection, values: Values) -> Result<Indexer, IndexerError> {
    check_api_key(&values.api_key)?;
    check_settings(&values.settings)?;
    let txn = db.begin().await?;
    let model = indexers::ActiveModel {
        name: Set(values.name),
        kind: Set(values.kind),
        url: Set(values.url),
        api_key: Set(values.api_key),
        categories: Set(values.categories),
        tv_categories: Set(values.tv_categories),
        priority: Set(values.priority),
        proxy_id: Set(values.proxy_id),
        enabled: Set(values.enabled),
        enable_rss: Set(values.enable_rss),
        enable_automatic_search: Set(values.enable_automatic_search),
        enable_interactive_search: Set(values.enable_interactive_search),
        enable_cross_seed: Set(values.enable_cross_seed),
        cross_seed_enabled_at: Set(values.enable_cross_seed.then(crate::now)),
        minimum_delay_seconds: Set(checked_minimum_delay(values.minimum_delay_seconds)),
        query_limit: Set(checked_limit(values.query_limit)),
        query_limit_period: Set(checked_period(&values.query_limit_period)),
        grab_limit: Set(checked_limit(values.grab_limit)),
        grab_limit_period: Set(checked_period(&values.grab_limit_period)),
        request_timeout_seconds: Set(checked_request_timeout(values.request_timeout_seconds)),
        minimum_seeders: Set(values.minimum_seeders),
        seed_ratio: Set(values.seed_ratio),
        seed_time_minutes: Set(values.seed_time_minutes),
        season_pack_seed_time_minutes: Set(values.season_pack_seed_time_minutes),
        seed_rule: Set(checked_seed_rule(&values.seed_rule)),
        prefer_magnet: Set(values.prefer_magnet),
        definition_id: Set(values.definition_id),
        settings: Set(values.settings),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await
    .map_err(write_error)?;
    set_tags(&txn, model.id, &values.tags).await?;
    txn.commit().await?;
    find(db, model.id).await?.ok_or(IndexerError::NotFound)
}

/// Replaces every editable field and the tag set in one transaction.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<Indexer, IndexerError> {
    let txn = crate::begin_immediate(db).await?;
    let updated = update_in(&txn, id, values).await?;
    txn.commit().await?;
    Ok(updated)
}

/// [`update`] on an existing transaction. The caller commits or rolls back.
pub async fn update_in(
    db: &impl ConnectionTrait,
    id: i32,
    values: Values,
) -> Result<Indexer, IndexerError> {
    check_api_key(&values.api_key)?;
    check_settings(&values.settings)?;
    let stored = indexers::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(IndexerError::NotFound)?;
    // Pointing the indexer somewhere else (or at last giving it a usable
    // key) makes an old back-off meaningless: the next search tries the
    // new endpoint at once instead of waiting out the old one's failure.
    let identity_changed = stored.url != values.url
        || stored.kind != values.kind
        || stored.api_key != values.api_key
        || stored.definition_id != values.definition_id
        || stored.settings != values.settings;
    let cross_seed_enabled_at = if !stored.enable_cross_seed && values.enable_cross_seed {
        Some(crate::now())
    } else if !values.enable_cross_seed {
        None
    } else {
        stored.cross_seed_enabled_at.clone()
    };
    let mut indexer: indexers::ActiveModel = stored.into();
    indexer.name = Set(values.name);
    indexer.kind = Set(values.kind);
    indexer.url = Set(values.url);
    indexer.api_key = Set(values.api_key);
    indexer.categories = Set(values.categories);
    indexer.tv_categories = Set(values.tv_categories);
    indexer.priority = Set(values.priority);
    indexer.proxy_id = Set(values.proxy_id);
    indexer.enabled = Set(values.enabled);
    indexer.enable_rss = Set(values.enable_rss);
    indexer.enable_automatic_search = Set(values.enable_automatic_search);
    indexer.enable_interactive_search = Set(values.enable_interactive_search);
    indexer.enable_cross_seed = Set(values.enable_cross_seed);
    indexer.cross_seed_enabled_at = Set(cross_seed_enabled_at);
    indexer.minimum_delay_seconds = Set(checked_minimum_delay(values.minimum_delay_seconds));
    indexer.query_limit = Set(checked_limit(values.query_limit));
    indexer.query_limit_period = Set(checked_period(&values.query_limit_period));
    indexer.grab_limit = Set(checked_limit(values.grab_limit));
    indexer.grab_limit_period = Set(checked_period(&values.grab_limit_period));
    indexer.request_timeout_seconds = Set(checked_request_timeout(values.request_timeout_seconds));
    indexer.minimum_seeders = Set(values.minimum_seeders);
    indexer.seed_ratio = Set(values.seed_ratio);
    indexer.seed_time_minutes = Set(values.seed_time_minutes);
    indexer.season_pack_seed_time_minutes = Set(values.season_pack_seed_time_minutes);
    indexer.seed_rule = Set(checked_seed_rule(&values.seed_rule));
    indexer.prefer_magnet = Set(values.prefer_magnet);
    indexer.definition_id = Set(values.definition_id);
    indexer.settings = Set(values.settings);
    if identity_changed {
        indexer.consecutive_failures = Set(0);
        indexer.backoff_until = Set(None);
    }
    indexer.update(db).await.map_err(write_error)?;
    set_tags(db, id, &values.tags).await?;
    find(db, id).await?.ok_or(IndexerError::NotFound)
}

/// Selects the cross-seed target indexers in one transaction. Turning a
/// target on records when it was enabled; turning it off clears the stamp.
pub async fn set_cross_seed_targets(
    db: &DatabaseConnection,
    target_ids: &[i32],
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    set_cross_seed_targets_in(&txn, target_ids).await?;
    txn.commit().await?;
    Ok(())
}

/// [`set_cross_seed_targets`] on an existing transaction. The caller commits
/// or rolls back.
pub async fn set_cross_seed_targets_in(
    db: &impl ConnectionTrait,
    target_ids: &[i32],
) -> Result<(), DbErr> {
    let now = crate::now();
    for model in indexers::Entity::find().all(db).await? {
        let selected = target_ids.contains(&model.id);
        if model.enable_cross_seed == selected {
            continue;
        }
        let mut active: indexers::ActiveModel = model.into();
        active.enable_cross_seed = Set(selected);
        active.cross_seed_enabled_at = Set(selected.then(|| now.clone()));
        active.update(db).await?;
    }
    Ok(())
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), IndexerError> {
    delete_in(db, id).await
}

/// [`delete`] on an existing transaction. The caller commits or rolls back.
pub async fn delete_in(db: &impl ConnectionTrait, id: i32) -> Result<(), IndexerError> {
    if indexers::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(IndexerError::NotFound);
    }
    Ok(())
}

/// Records the newest RSS item an indexer returned (issue #68).
pub async fn set_rss_last_seen(
    db: &DatabaseConnection,
    id: i32,
    guid: &str,
    published_at: Option<&str>,
) -> Result<(), DbErr> {
    indexers::Entity::update_many()
        .col_expr(
            indexers::Column::RssLastSeenGuid,
            Expr::value(Some(guid.to_owned())),
        )
        .col_expr(
            indexers::Column::RssLastSeenAt,
            Expr::value(published_at.map(str::to_owned)),
        )
        .filter(indexers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// The longest back-off wait, in seconds (issue #336): even an indexer
/// asking for longer (or failing for days) is tried again within a day.
pub const MAX_BACKOFF_SECONDS: u64 = 86_400;
/// The first back-off wait, in seconds, before it doubles per failure.
pub const BACKOFF_BASE_SECONDS: u64 = 60;
/// The largest configurable per-indexer minimum delay, in seconds (a day).
pub const MAX_MINIMUM_DELAY_SECONDS: i32 = MAX_BACKOFF_SECONDS as i32;
/// The largest configurable query or grab limit per window (issue #724).
pub const MAX_LIMIT_PER_WINDOW: i32 = 1_000_000;
/// The request timeout an indexer gets when none is configured (issue #724).
pub const DEFAULT_REQUEST_TIMEOUT_SECONDS: i32 = 30;
/// The largest configurable per-indexer request timeout, in seconds (issue #724).
pub const MAX_REQUEST_TIMEOUT_SECONDS: i32 = 300;

fn checked_minimum_delay(seconds: i32) -> i32 {
    seconds.clamp(0, MAX_MINIMUM_DELAY_SECONDS)
}

fn checked_limit(limit: i32) -> i32 {
    limit.clamp(0, MAX_LIMIT_PER_WINDOW)
}

fn checked_period(period: &str) -> String {
    crate::indexer_usage::Period::parse(period)
        .unwrap_or(crate::indexer_usage::Period::Day)
        .as_str()
        .to_owned()
}

fn checked_request_timeout(seconds: i32) -> i32 {
    seconds.clamp(1, MAX_REQUEST_TIMEOUT_SECONDS)
}

fn checked_seed_rule(rule: &str) -> String {
    unseenarr_core::seed_obligation::SeedRule::parse(rule)
        .unwrap_or(unseenarr_core::seed_obligation::SeedRule::Both)
        .as_str()
        .to_owned()
}

/// How long to wait before using an indexer again after a retryable
/// failure (issue #336, docs/08-integrations.md): the wait the indexer
/// asked for (`Retry-After`), when it gave one, else an exponential wait
/// from [`BACKOFF_BASE_SECONDS`] doubling per consecutive failure. The
/// indexer's own `minimum_delay_seconds` (its spacing between requests)
/// floors the wait either way, and no wait is longer than
/// [`MAX_BACKOFF_SECONDS`].
pub fn backoff_wait(
    consecutive_failures: i32,
    retry_after: Option<Duration>,
    minimum_delay_seconds: i32,
) -> Duration {
    let exponential = {
        let doublings = consecutive_failures.saturating_sub(1).max(0) as u32;
        BACKOFF_BASE_SECONDS
            .saturating_mul(1u64 << doublings.min(63))
            .min(MAX_BACKOFF_SECONDS)
    };
    let suggested = retry_after.map_or(exponential, |wait| {
        wait.as_secs()
            .saturating_add(u64::from(wait.subsec_nanos() > 0))
            .min(MAX_BACKOFF_SECONDS)
    });
    let floor = u64::try_from(checked_minimum_delay(minimum_delay_seconds)).unwrap_or(0);
    Duration::from_secs(suggested.max(floor).min(MAX_BACKOFF_SECONDS))
}

/// The instant until which `model` is backed off at `now`, when that
/// instant is still in the future. An unreadable stored timestamp counts
/// as not backed off, so a corrupt row cannot hide an indexer forever.
pub fn backed_off_until(model: &indexers::Model, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let until = model.backoff_until.as_deref()?;
    let until = DateTime::parse_from_rfc3339(until)
        .ok()?
        .with_timezone(&Utc);
    (until > now).then_some(until)
}

fn format_timestamp(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Records one retryable failure: bumps the consecutive count and backs
/// the indexer off until `now + wait` (see [`backoff_wait`]). Returns the
/// updated indexer, or `None` when it no longer exists.
pub async fn record_failure(
    db: &DatabaseConnection,
    id: i32,
    retry_after: Option<Duration>,
    now: DateTime<Utc>,
) -> Result<Option<Indexer>, DbErr> {
    loop {
        let Some(model) = indexers::Entity::find_by_id(id).one(db).await? else {
            return Ok(None);
        };
        let failures = model.consecutive_failures.saturating_add(1).max(1);
        let wait = backoff_wait(failures, retry_after, model.minimum_delay_seconds);
        let until = now + TimeDelta::from_std(wait).unwrap_or_default();
        let changed = indexers::Entity::update_many()
            .col_expr(indexers::Column::ConsecutiveFailures, Expr::value(failures))
            .col_expr(
                indexers::Column::BackoffUntil,
                Expr::value(Some(format_timestamp(until))),
            )
            .filter(indexers::Column::Id.eq(id))
            .filter(indexers::Column::ConsecutiveFailures.eq(model.consecutive_failures))
            .filter(indexers::Column::MinimumDelaySeconds.eq(model.minimum_delay_seconds))
            .filter(indexers::Column::Url.eq(model.url.clone()))
            .filter(indexers::Column::Kind.eq(model.kind.clone()))
            .filter(indexers::Column::ApiKey.eq(model.api_key.clone()))
            .exec(db)
            .await?;
        if changed.rows_affected > 0 {
            return find(db, id).await;
        }

        // A concurrent failure/success changed the counter; retry from the
        // current value so failures are not lost. An identity edit clears
        // the old endpoint's back-off, so an in-flight failure from it must
        // not poison the new endpoint.
        let Some(current) = indexers::Entity::find_by_id(id).one(db).await? else {
            return Ok(None);
        };
        if current.url != model.url
            || current.kind != model.kind
            || current.api_key != model.api_key
        {
            return Ok(None);
        }
    }
}

/// Clears the failure count and back-off after a success. A row that is
/// already clean is left untouched, so healthy indexers are not rewritten
/// on every search. The conditional update is retried if a concurrent
/// failure changed the state in the meantime.
pub async fn record_success(db: &DatabaseConnection, id: i32) -> Result<Indexer, DbErr> {
    loop {
        let Some(model) = indexers::Entity::find_by_id(id).one(db).await? else {
            return Err(DbErr::Custom("indexer not found".into()));
        };
        if model.consecutive_failures == 0 && model.backoff_until.is_none() {
            return find(db, id)
                .await?
                .ok_or(DbErr::Custom("indexer not found".into()));
        }
        let mut update = indexers::Entity::update_many()
            .col_expr(indexers::Column::ConsecutiveFailures, Expr::value(0))
            .col_expr(indexers::Column::BackoffUntil, Expr::value(None::<String>))
            .filter(indexers::Column::Id.eq(id))
            .filter(indexers::Column::ConsecutiveFailures.eq(model.consecutive_failures))
            .filter(indexers::Column::Url.eq(model.url.clone()))
            .filter(indexers::Column::Kind.eq(model.kind.clone()))
            .filter(indexers::Column::ApiKey.eq(model.api_key.clone()));
        update = match &model.backoff_until {
            Some(until) => update.filter(indexers::Column::BackoffUntil.eq(until.clone())),
            None => update.filter(indexers::Column::BackoffUntil.is_null()),
        };
        let changed = update.exec(db).await?;
        if changed.rows_affected > 0 {
            return find(db, id)
                .await?
                .ok_or(DbErr::Custom("indexer not found".into()));
        }

        let Some(current) = indexers::Entity::find_by_id(id).one(db).await? else {
            return Err(DbErr::Custom("indexer not found".into()));
        };
        if current.url != model.url
            || current.kind != model.kind
            || current.api_key != model.api_key
        {
            return find(db, id)
                .await?
                .ok_or(DbErr::Custom("indexer not found".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::entities::tags;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            kind: "torznab".into(),
            url: "http://indexer.test/api".into(),
            api_key: "v1:needle-1234:y".into(),
            categories: json!([2000]),
            tv_categories: json!([5000]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
            minimum_delay_seconds: 0,
            query_limit: 0,
            query_limit_period: "day".into(),
            grab_limit: 0,
            grab_limit_period: "day".into(),
            request_timeout_seconds: DEFAULT_REQUEST_TIMEOUT_SECONDS,
            minimum_seeders: None,
            seed_ratio: None,
            seed_time_minutes: None,
            season_pack_seed_time_minutes: None,
            seed_rule: "both".into(),
            prefer_magnet: true,
            definition_id: None,
            settings: json!({}),
            tags: vec![],
        }
    }

    async fn tag(db: &DatabaseConnection, label: &str) -> i32 {
        tags::ActiveModel {
            label: Set(label.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let (a, b) = (tag(&db, "a").await, tag(&db, "b").await);

        let mut with_tags = values("Beta");
        with_tags.tags = vec![b, a, a];
        let beta = create(&db, with_tags).await.unwrap();
        assert_eq!(beta.tags, [a, b]);
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(IndexerError::NameTaken)
        ));
        let mut unknown = values("Gamma");
        unknown.tags = vec![999];
        assert!(matches!(
            create(&db, unknown).await,
            Err(IndexerError::UnknownTag)
        ));
        assert!(
            find(&db, beta.model.id).await.unwrap().is_some()
                && list(&db).await.unwrap().len() == 2,
            "a failed create leaves nothing behind"
        );

        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.model.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Beta");
        changed.priority = 10;
        changed.minimum_delay_seconds = 45;
        changed.tags = vec![a];
        let updated = update(&db, beta.model.id, changed).await.unwrap();
        assert_eq!((updated.model.priority, updated.tags), (10, vec![a]));
        assert_eq!(updated.model.minimum_delay_seconds, 45);
        assert_eq!(updated.model.consecutive_failures, 0);
        assert_eq!(updated.model.backoff_until, None);
        assert!(matches!(
            update(&db, 999, values("x")).await,
            Err(IndexerError::NotFound)
        ));

        delete(&db, beta.model.id).await.unwrap();
        assert!(matches!(
            delete(&db, beta.model.id).await,
            Err(IndexerError::NotFound)
        ));
        let links = indexer_tags::Entity::find().all(&db).await.unwrap();
        assert!(links.is_empty(), "tag links are deleted with the indexer");
    }

    #[tokio::test]
    async fn plain_text_api_key_is_refused_and_debug_redacts_the_key() {
        let (db, _dir) = temp_db().await;

        let mut plain = values("Plain");
        plain.api_key = "hunter2-plain".into();
        let plain_debug = format!("{plain:?}");
        assert!(!plain_debug.contains("hunter2-plain"), "{plain_debug}");
        assert!(
            plain_debug.contains(crate::secret::REDACTED),
            "{plain_debug}"
        );
        let refused = create(&db, plain).await.unwrap_err();
        assert!(
            !format!("{refused:?}").contains("hunter2-plain"),
            "the error must not carry the value: {refused:?}"
        );
        assert!(
            list(&db).await.unwrap().is_empty(),
            "a refused create leaves nothing behind"
        );

        let created = create(&db, values("Encrypted")).await.unwrap();
        let model_debug = format!("{:?}", created.model);
        assert!(!model_debug.contains("needle-1234"), "{model_debug}");
        assert!(
            model_debug.contains(crate::secret::REDACTED),
            "{model_debug}"
        );

        let mut plain_update = values("Encrypted");
        plain_update.api_key = "hunter2-plain".into();
        assert!(update(&db, created.model.id, plain_update).await.is_err());
        assert_eq!(
            find(&db, created.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .api_key,
            "v1:needle-1234:y",
            "a refused update keeps the stored key"
        );

        // Empty is the unset sentinel for an indexer imported without a key.
        let mut unset = values("Unset");
        unset.api_key = String::new();
        create(&db, unset).await.unwrap();
    }

    #[test]
    fn each_search_kind_needs_the_indexer_enabled_and_its_own_switch() {
        let mut model = create_model(Values {
            enable_rss: true,
            enable_automatic_search: false,
            enable_interactive_search: true,
            ..values("Switch")
        });
        assert!(SearchKind::Rss.allowed(&model));
        assert!(!SearchKind::Automatic.allowed(&model));
        assert!(SearchKind::Interactive.allowed(&model));

        model.enabled = false;
        assert!(!SearchKind::Rss.allowed(&model));
        assert!(!SearchKind::Interactive.allowed(&model));

        model.enabled = true;
        model.enable_rss = false;
        assert!(!SearchKind::Rss.allowed(&model));
        assert!(SearchKind::Interactive.allowed(&model));
    }

    fn create_model(values: Values) -> indexers::Model {
        indexers::Model {
            id: 1,
            name: values.name,
            kind: values.kind,
            url: values.url,
            api_key: values.api_key,
            categories: values.categories,
            tv_categories: values.tv_categories,
            priority: values.priority,
            proxy_id: values.proxy_id,
            enabled: values.enabled,
            enable_rss: values.enable_rss,
            enable_automatic_search: values.enable_automatic_search,
            enable_interactive_search: values.enable_interactive_search,
            enable_cross_seed: values.enable_cross_seed,
            cross_seed_enabled_at: None,
            created_at: String::new(),
            rss_last_seen_guid: None,
            rss_last_seen_at: None,
            consecutive_failures: 0,
            backoff_until: None,
            minimum_delay_seconds: values.minimum_delay_seconds,
            definition_id: values.definition_id,
            settings: values.settings,
            query_limit: values.query_limit,
            query_limit_period: values.query_limit_period,
            grab_limit: values.grab_limit,
            grab_limit_period: values.grab_limit_period,
            request_timeout_seconds: values.request_timeout_seconds,
            minimum_seeders: values.minimum_seeders,
            seed_ratio: values.seed_ratio,
            seed_time_minutes: values.seed_time_minutes,
            season_pack_seed_time_minutes: values.season_pack_seed_time_minutes,
            seed_rule: values.seed_rule,
            prefer_magnet: values.prefer_magnet,
        }
    }

    #[test]
    fn backoff_wait_doubles_retry_after_wins_and_the_floor_applies() {
        // No guidance from the indexer: 60 s doubling per failure.
        assert_eq!(backoff_wait(1, None, 0), Duration::from_secs(60));
        assert_eq!(backoff_wait(2, None, 0), Duration::from_secs(120));
        assert_eq!(backoff_wait(4, None, 0), Duration::from_secs(480));
        assert_eq!(backoff_wait(0, None, 0), Duration::from_secs(60));
        // The exponential wait is capped at a day however often it failed.
        assert_eq!(
            backoff_wait(40, None, 0),
            Duration::from_secs(MAX_BACKOFF_SECONDS)
        );
        // A stated Retry-After replaces the exponential wait...
        assert_eq!(
            backoff_wait(3, Some(Duration::from_secs(30)), 0),
            Duration::from_secs(30)
        );
        assert_eq!(
            backoff_wait(1, Some(Duration::from_secs(3600)), 0),
            Duration::from_secs(3600)
        );
        // ...but is capped too, and never rounded below what was asked.
        assert_eq!(
            backoff_wait(1, Some(Duration::from_secs(u64::MAX)), 0),
            Duration::from_secs(MAX_BACKOFF_SECONDS)
        );
        assert_eq!(
            backoff_wait(1, Some(Duration::from_millis(1500)), 0),
            Duration::from_secs(2)
        );
        // The configured minimum delay floors every wait.
        assert_eq!(
            backoff_wait(1, Some(Duration::from_secs(30)), 300),
            Duration::from_secs(300)
        );
        assert_eq!(backoff_wait(1, None, 300), Duration::from_secs(300));
        assert_eq!(backoff_wait(1, None, -5), Duration::from_secs(60));
    }

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(second, 0).unwrap()
    }

    #[tokio::test]
    async fn concurrent_failures_all_increment_the_counter() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Concurrent")).await.unwrap();
        let id = created.model.id;
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let db = db.clone();
            tasks.spawn(async move { record_failure(&db, id, None, at(1_700_000_000)).await });
        }
        while let Some(result) = tasks.join_next().await {
            result.expect("failure task").expect("failure update");
        }

        let stored = find(&db, id).await.unwrap().unwrap();
        assert_eq!(stored.model.consecutive_failures, 8);
        assert_eq!(
            backed_off_until(&stored.model, at(1_700_000_000)).unwrap(),
            at(1_700_000_000) + TimeDelta::seconds(7_680)
        );
    }

    #[tokio::test]
    async fn failures_back_off_until_the_wait_passes_and_success_resets() {
        let (db, _dir) = temp_db().await;
        let mut guarded = values("Guarded");
        guarded.minimum_delay_seconds = 90;
        let created = create(&db, guarded).await.unwrap();
        let id = created.model.id;
        assert_eq!(created.model.minimum_delay_seconds, 90);
        assert!(backed_off_until(&created.model, at(1_700_000_000)).is_none());

        // First failure with no guidance: the 90 s floor beats 60 s.
        let failed = record_failure(&db, id, None, at(1_700_000_000))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.model.consecutive_failures, 1);
        assert_eq!(
            backed_off_until(&failed.model, at(1_700_000_000)).unwrap(),
            at(1_700_000_090)
        );
        assert!(backed_off_until(&failed.model, at(1_700_000_090)).is_none());
        assert!(backed_off_until(&failed.model, at(1_700_000_091)).is_none());

        // A stated Retry-After wins over both the exponential wait and,
        // when it is longer, the floor.
        let failed = record_failure(&db, id, Some(Duration::from_secs(600)), at(1_700_000_091))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.model.consecutive_failures, 2);
        assert_eq!(
            backed_off_until(&failed.model, at(1_700_000_091)).unwrap(),
            at(1_700_000_691)
        );

        // Success clears the count and the back-off.
        let cleared = record_success(&db, id).await.unwrap();
        assert_eq!(cleared.model.consecutive_failures, 0);
        assert_eq!(cleared.model.backoff_until, None);
        // A second success on a clean row is a no-op success.
        record_success(&db, id).await.unwrap();
        assert!(
            record_failure(&db, 999, None, at(1_700_000_000))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn success_clears_failures_even_with_no_backoff_timestamp() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Unstamped")).await.unwrap();
        let id = created.model.id;
        let mut active: indexers::ActiveModel = created.model.into();
        active.consecutive_failures = Set(2);
        active.backoff_until = Set(None);
        active.update(&db).await.unwrap();

        let cleared = record_success(&db, id).await.unwrap();
        assert_eq!(cleared.model.consecutive_failures, 0);
        assert_eq!(cleared.model.backoff_until, None);
    }

    #[tokio::test]
    async fn editing_the_url_or_key_clears_a_backoff_but_a_rename_does_not() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Moving")).await.unwrap();
        let id = created.model.id;
        record_failure(&db, id, None, at(1_700_000_000))
            .await
            .unwrap()
            .unwrap();

        let mut renamed = values("Renamed");
        renamed.url = created.model.url.clone();
        renamed.api_key = created.model.api_key.clone();
        let renamed = update(&db, id, renamed).await.unwrap();
        assert_eq!(
            renamed.model.consecutive_failures, 1,
            "a rename keeps the back-off"
        );

        let mut moved = values("Renamed");
        moved.url = "http://elsewhere.test/api".into();
        moved.api_key = created.model.api_key.clone();
        let moved = update(&db, id, moved).await.unwrap();
        assert_eq!(moved.model.consecutive_failures, 0);
        assert_eq!(moved.model.backoff_until, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn rss_update_is_a_noop_when_the_indexer_is_deleted_concurrently() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Before")).await.unwrap();
        let id = created.model.id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let updated = tokio::spawn(async move {
            set_rss_last_seen(&task_db, id, "guid-1", Some("2026-01-01T00:00:00.000Z")).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        indexers::Entity::delete_by_id(id)
            .exec(&hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        updated.await.unwrap().unwrap();
        assert!(find(&db, id).await.unwrap().is_none());
        set_rss_last_seen(&db, 999, "guid", None).await.unwrap();
    }

    #[tokio::test]
    async fn settings_round_trip_and_debug_redacts_them() {
        let (db, _dir) = temp_db().await;
        let mut definition = values("Definition");
        definition.kind = "cardigann".into();
        definition.api_key = String::new();
        definition.definition_id = Some("tracker".into());
        definition.settings = json!({
            "username": "alice",
            "password": "v1:needle-1234:y",
        });
        let debug_values = format!("{definition:?}");
        assert!(!debug_values.contains("needle-1234"), "{debug_values}");
        assert!(!debug_values.contains("alice"), "{debug_values}");
        assert!(
            debug_values.contains(crate::secret::REDACTED),
            "{debug_values}"
        );

        let created = create(&db, definition).await.unwrap();
        assert_eq!(created.model.definition_id.as_deref(), Some("tracker"));
        assert_eq!(created.model.settings["username"], "alice");
        let debug_model = format!("{:?}", created.model);
        assert!(!debug_model.contains("needle-1234"), "{debug_model}");
        assert!(!debug_model.contains("alice"), "{debug_model}");
        assert!(
            debug_model.contains(crate::secret::REDACTED),
            "{debug_model}"
        );

        let mut changed = values("Definition");
        changed.kind = "cardigann".into();
        changed.api_key = String::new();
        changed.definition_id = Some("tracker".into());
        changed.settings = json!({ "username": "bob" });
        let updated = update(&db, created.model.id, changed).await.unwrap();
        assert_eq!(updated.model.settings, json!({ "username": "bob" }));

        let mut bad = values("Bad settings");
        bad.settings = json!({ "password": 123 });
        assert!(create(&db, bad).await.is_err());
        assert_eq!(
            list(&db)
                .await
                .unwrap()
                .into_iter()
                .filter(|row| row.model.name == "Bad settings")
                .count(),
            0
        );

        let mut plaintext = values("Plain secret");
        plaintext.settings = json!({ "username": "alice", "password": "hunter2" });
        assert!(create(&db, plaintext).await.is_err());
        let mut empty_secret = values("Empty secret");
        empty_secret.settings = json!({ "password": "" });
        assert!(create(&db, empty_secret).await.is_ok());
    }
}
