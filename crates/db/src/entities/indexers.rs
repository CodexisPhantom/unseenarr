use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "indexers")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub kind: String,
    pub url: String,
    /// Encrypted (`v1:...`), never plain text. Empty while no key is set.
    pub api_key: String,
    pub categories: Json,
    /// Torznab categories for shows (for example `[5000]`). TV search uses
    /// these when set and falls back to `categories` when empty.
    pub tv_categories: Json,
    pub priority: i32,
    /// The proxy for this indexer's traffic, or `None` to connect directly.
    pub proxy_id: Option<i32>,
    pub enabled: bool,
    /// Use this indexer for the RSS sync (issue #722).
    pub enable_rss: bool,
    /// Use this indexer for automatic searches: missing searches, searches
    /// after an add and searches after a failed download (issue #722).
    pub enable_automatic_search: bool,
    /// Use this indexer for interactive searches: the release list a user
    /// opens by hand (issue #722).
    pub enable_interactive_search: bool,
    /// Use this indexer as a target for cross-seeding (issue #746). Off by
    /// default.
    pub enable_cross_seed: bool,
    /// UTC ISO 8601 when `enable_cross_seed` was last turned on. Completion
    /// searches only cover downloads completed after this instant.
    pub cross_seed_enabled_at: Option<String>,
    pub created_at: String,
    /// The newest item the RSS sync has seen (issue #68).
    pub rss_last_seen_guid: Option<String>,
    /// Publish timestamp of that item, as an ISO 8601 string.
    pub rss_last_seen_at: Option<String>,
    /// Consecutive retryable failures since the last success (issue #336).
    /// Search and RSS skip the indexer while `backoff_until` is in the
    /// future; a success resets both fields to 0 and null.
    pub consecutive_failures: i32,
    /// ISO 8601 timestamp until which the indexer is backed off, or null
    /// when it may be used at once.
    pub backoff_until: Option<String>,
    /// Minimum seconds between requests to this indexer, and a floor under
    /// every back-off wait (issue #336). Zero adds no spacing or extra floor.
    pub minimum_delay_seconds: i32,
    /// The stored Cardigann definition this indexer runs (issue #712). Null
    /// for Torznab, Newznab and coded tracker indexers.
    pub definition_id: Option<String>,
    /// Definition settings as a JSON object (issue #713). Secret values hold
    /// `v1:...` ciphertext; the whole object is redacted in `Debug`.
    pub settings: Json,
    /// Maximum queries per `query_limit_period` (issue #724). Zero: no limit.
    pub query_limit: i32,
    /// The window of `query_limit`: `hour` or `day` (issue #724).
    pub query_limit_period: String,
    /// Maximum grabs per `grab_limit_period` (issue #724). Zero: no limit.
    pub grab_limit: i32,
    /// The window of `grab_limit`: `hour` or `day` (issue #724).
    pub grab_limit_period: String,
    /// Request timeout in seconds for every request to this indexer
    /// (issue #724). Defaults to 30.
    pub request_timeout_seconds: i32,
    /// Releases from this indexer with fewer seeders are rejected (issue
    /// #725). Null keeps the `search.minimum_seeders` setting.
    pub minimum_seeders: Option<i32>,
    /// Seed ratio goal sent to qBittorrent when it adds a torrent from this
    /// indexer (issue #725). Null keeps the client's global rule.
    pub seed_ratio: Option<f64>,
    /// Seeding time goal in minutes sent to qBittorrent (issue #725). Null
    /// keeps the client's global rule.
    pub seed_time_minutes: Option<i32>,
    /// Seeding time goal in minutes for season packs, falling back to
    /// `seed_time_minutes` when null (issue #725).
    pub season_pack_seed_time_minutes: Option<i32>,
    /// How minimum ratio and seed time combine in a seeding obligation
    /// (issue #738): `either` or `both`. Defaults to `both`.
    pub seed_rule: String,
    /// Add a release's magnet link instead of fetching its torrent file when
    /// the release has both (issue #725).
    pub prefer_magnet: bool,
}

// Manual `Debug`: the derived one would print the stored API key (ADR 0011).
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("api_key", &REDACTED)
            .field("categories", &self.categories)
            .field("tv_categories", &self.tv_categories)
            .field("priority", &self.priority)
            .field("proxy_id", &self.proxy_id)
            .field("enabled", &self.enabled)
            .field("enable_rss", &self.enable_rss)
            .field("enable_automatic_search", &self.enable_automatic_search)
            .field("enable_interactive_search", &self.enable_interactive_search)
            .field("enable_cross_seed", &self.enable_cross_seed)
            .field("cross_seed_enabled_at", &self.cross_seed_enabled_at)
            .field("created_at", &self.created_at)
            .field("rss_last_seen_guid", &self.rss_last_seen_guid)
            .field("rss_last_seen_at", &self.rss_last_seen_at)
            .field("consecutive_failures", &self.consecutive_failures)
            .field("backoff_until", &self.backoff_until)
            .field("minimum_delay_seconds", &self.minimum_delay_seconds)
            .field("definition_id", &self.definition_id)
            .field("settings", &REDACTED)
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
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
