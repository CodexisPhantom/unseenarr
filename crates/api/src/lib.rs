//! HTTP API: routes, the OpenAPI document and the Axum router.

#![recursion_limit = "256"]

pub mod access;
mod ai_approvals;
pub mod ai_chat;
mod ai_providers;
pub mod ai_rules;
mod ai_settings;
mod api_keys;
pub mod audit;
pub mod auth;
mod auth_settings;
mod automation;
pub mod backups;
pub mod base_path;
mod blocklist;
mod calendar;
mod collections;
pub mod compat;
mod compat_addresses;
pub mod cross_seed;
mod cross_seed_settings;
mod cross_seeds;
mod custom_formats;
mod dashboard;
mod definition_indexers;
pub mod definitions;
mod download_clients;
pub mod downloads;
mod downloads_settings;
pub mod error;
pub mod events;
mod grab;
mod health;
mod history;
mod import_exclusions;
mod import_settings;
pub mod import_sources;
pub mod importer;
mod indexer_backoff;
mod indexer_caps;
mod indexer_factory;
mod indexer_history;
mod indexer_limits;
mod indexer_ranking;
pub mod indexer_sync;
mod indexers;
mod libraries;
mod library;
pub mod logs;
mod lookup;
mod manual_import;
pub mod mcp;
mod mcp_confirm;
mod me;
mod metrics;
pub mod missing_search;
mod movies;
mod naming_settings;
pub mod notifications;
mod organize;
mod owner;
mod profiles;
mod prowlarr_api;
mod prowlarr_feed;
mod proxy;
mod quality_definitions;
mod queue;
pub mod radarr;
mod radarr_dashboard;
mod radarr_movies;
mod radarr_recyclarr;
mod recycle_bin;
mod release_search;
mod releases;
mod requests;
mod requests_settings;
pub mod retention;
mod roles;
mod root_folders;
pub mod rss;
pub mod scheduler;
mod scoring_settings;
mod search_settings;
mod seeding;
pub mod setup;
mod shows;
pub mod shutdown;
pub mod sonarr;
mod sonarr_dashboard;
mod sonarr_episodes;
mod sonarr_series;
pub(crate) mod stream_access;
pub mod subtitles;
mod tags;
mod tasks;
mod tasks_settings;
mod tmdb;
pub mod tools;
mod trash_guides;
mod tv_releases;
mod tvdb;
mod users;
mod wanted;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use better_auth::integrations::axum::AxumIntegration;
use better_auth::{AuthError, AuthResult};
use db::DatabaseConnection;
use unseenarr_core::permission::Permission;
use utoipa::OpenApi;
use utoipa_axum::routes;

use crate::access::ApiRouter;
use crate::error::Problem;

#[derive(Clone)]
pub struct AppState {
    pub events: events::EventBus,
    pub db: DatabaseConnection,
    /// The mount prefix from UNSEENARR_BASE_URL; empty at the root.
    pub base_path: String,
    /// The origin (scheme, host, port) of UNSEENARR_BASE_URL, when it parses.
    /// The CSRF Origin check compares cookie mutations against this; without
    /// one it compares against the request `Host` instead (docs/11-security.md).
    pub base_origin: Option<String>,
    /// CIDRs from `UNSEENARR_TRUSTED_PROXIES` whose `X-Forwarded-For` chain
    /// is trusted when resolving the client address (docs/10-configuration.md).
    pub trusted_proxies: Arc<[ipnet::IpNet]>,
    pub auth: auth::Auth,
    pub policy: auth::Policy,
    pub setup: setup::Setup,
    /// Encrypts the integration secrets (ADR 0011).
    pub secrets: db::secret::SecretKey,
    /// Signs destructive MCP confirmations (ADR 0015).
    pub(crate) mcp_confirmation_key: [u8; 32],
    /// Outstanding destructive MCP confirmation nonces.
    pub(crate) mcp_confirmations: mcp_confirm::Outstanding,
    /// How long a destructive MCP confirmation stays valid.
    pub mcp_confirmation_ttl: std::time::Duration,
    /// The client for TMDB and the other metadata calls.
    pub http: unseenarr_core::http::OutboundClient,
    /// Tests point this at a mock server.
    pub tmdb_base_url: String,
    /// Tests point this at a mock server.
    pub tvdb_base_url: String,
    /// The TVDB client from the last call, kept so its login token is reused
    /// between requests (`crate::tvdb::tvdb_client`).
    pub(crate) tvdb_cache: Arc<std::sync::Mutex<Option<tvdb::CachedTvdbClient>>>,
    /// Tests point this at a mock server.
    pub opensubtitles_base_url: String,
    /// The minimum delay between two OpenSubtitles calls; tests use zero.
    pub subtitles_min_delay: std::time::Duration,
    /// Settings given as `UNSEENARR_SETTING_<KEY>`: they win over the table and
    /// cannot be changed through the API (docs/10-configuration.md).
    pub settings_overrides: db::settings::Overrides,
    /// Directory holding daily JSONL log files (`unseenarr-YYYY-MM-DD.log`).
    pub logs_dir: PathBuf,
    /// Directory holding database backups (`unseenarr-<timestamp>.db`).
    pub backups_dir: PathBuf,
    /// Short-lived cache of manual search results, keyed by release id, so
    /// grab requests can look up a searched release without re-querying.
    pub search_cache: unseenarr_core::search::SearchCache,
    /// Serializes grabs per movie profile, so one profile gets one download.
    pub(crate) grabs: grab::ProfileLocks,
    /// Download ids currently being imported by either the poll loop or a manual retry.
    pub(crate) import_in_flight: Arc<std::sync::Mutex<std::collections::HashSet<i32>>>,
    /// The import sources whose import is running.
    pub(crate) import_runs: import_sources::RunSet,
    /// Throttles compat `RefreshMonitoredDownloads` client polls (issue #370).
    pub(crate) compat_refresh: downloads::CompatRefreshGate,
    /// Live client statuses reused by compat queue reads (issue #370).
    pub(crate) live_status_cache: queue::LiveStatusCache,
    /// UTC ISO 8601 timestamp recorded when the server state was created.
    pub started_at: String,
    /// In-process request, task and queue metrics (issue #382, `crate::metrics`).
    pub metrics: metrics::Metrics,
    /// The background task runner, when this state serves the application.
    pub scheduler: Option<Arc<scheduler::Scheduler>>,
    /// Cancelled when graceful shutdown begins. Shared by the scheduler
    /// loops, run-now executions and SSE streams so all of them end and
    /// drain instead of being dropped with the runtime (issue #374).
    pub shutdown: shutdown::ShutdownToken,
    /// Where the TRaSH guide data is downloaded from. Tests point this at a mock.
    pub trash_source: unseenarr_core::trash::Source,
    /// Serializes syncs from the scheduled task and the sync endpoint.
    pub(crate) trash_sync: Arc<tokio::sync::Mutex<()>>,
    /// Where definition updates are downloaded from. Tests point this at a
    /// mock; `None` uses the settings.
    pub definitions_source: Option<definitions::UpdateSource>,
    /// Serializes definition updates from the scheduled task and the endpoint.
    pub(crate) definitions_sync: Arc<tokio::sync::Mutex<()>>,
    /// Serializes indexer sync and takeover runs across the task and endpoints.
    pub(crate) indexer_sync_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-indexer request pacers (issue #336).
    pub(crate) indexer_pacers: crate::indexer_backoff::IndexerPacers,
    /// Parsed indexer capabilities cached between searches (issue #702).
    pub(crate) indexer_caps: crate::indexer_caps::IndexerCapsCache,
    /// Queues indexer request history rows for one background writer
    /// (issue #723).
    pub(crate) indexer_history: crate::indexer_history::HistoryWriter,
    /// Per-indexer query and grab counters for the limits (issue #724).
    pub(crate) indexer_limits: crate::indexer_limits::Limiter,
    /// Wakes open AI chat stream followers when a part is stored.
    pub(crate) ai_chat: ai_chat::ChatBus,
    /// Threads with an AI reply turn in flight.
    pub(crate) ai_turns: ai_chat::TurnSet,
    /// In-process headroom reserved against the daily AI token caps.
    pub(crate) ai_budget: ai_settings::BudgetReservations,
    /// Queued completion and RSS cross-seed jobs for the background worker.
    pub(crate) cross_seed_trigger: crate::cross_seed::Trigger,
}

impl AppState {
    /// Tells connected clients that a movie row changed.
    pub fn publish_movie_changed(&self, id: i32) {
        self.publish_movie_changed_scoped(id, None);
    }

    /// Tells connected clients with access to `library_id` that a movie row
    /// changed.
    pub fn publish_movie_changed_in_library(&self, id: i32, library_id: i32) {
        self.publish_movie_changed_scoped(id, Some(library_id));
    }

    fn publish_movie_changed_scoped(&self, id: i32, library_id: Option<i32>) {
        self.events.publish(crate::events::AppEvent {
            kind: "movie.updated".to_owned(),
            data: serde_json::json!({ "id": id }),
            permission: Some(unseenarr_core::permission::Permission::LibraryRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// Tells connected clients that a show row changed.
    pub fn publish_show_changed(&self, id: i32) {
        self.publish_show_changed_scoped(id, None);
    }

    /// Tells connected clients with access to `library_id` that a show row
    /// changed.
    pub fn publish_show_changed_in_library(&self, id: i32, library_id: i32) {
        self.publish_show_changed_scoped(id, Some(library_id));
    }

    fn publish_show_changed_scoped(&self, id: i32, library_id: Option<i32>) {
        self.events.publish(crate::events::AppEvent {
            kind: "show.updated".to_owned(),
            data: serde_json::json!({ "id": id }),
            permission: Some(unseenarr_core::permission::Permission::LibraryRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// Re-reads grants for one user: sent only to that user.
    pub fn publish_permissions_changed(&self, user_id: &str) {
        self.events.publish(crate::events::AppEvent {
            kind: "permissions.changed".to_owned(),
            data: serde_json::Value::String(user_id.to_owned()),
            permission: None,
            library_id: None,
            target_user: Some(user_id.to_owned()),
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// A download's progress moved, visible to `queue:read` holders.
    pub fn publish_download_progress(&self, id: i32, progress: f64) {
        self.publish_download_progress_scoped(id, progress, None);
    }

    /// A download's progress moved, visible to `queue:read` holders in
    /// `library_id`.
    pub fn publish_download_progress_in_library(&self, id: i32, progress: f64, library_id: i32) {
        self.publish_download_progress_scoped(id, progress, Some(library_id));
    }

    fn publish_download_progress_scoped(&self, id: i32, progress: f64, library_id: Option<i32>) {
        self.events.publish(crate::events::AppEvent {
            kind: "download.progress".to_owned(),
            data: serde_json::json!({ "id": id, "progress": progress }),
            permission: Some(unseenarr_core::permission::Permission::QueueRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// A download changed state, visible to `queue:read` holders.
    pub fn publish_download_state(&self, id: i32, state: &str) {
        self.publish_download_state_scoped(id, state, None);
    }

    /// A download changed state, visible to `queue:read` holders in
    /// `library_id`.
    pub fn publish_download_state_in_library(&self, id: i32, state: &str, library_id: i32) {
        self.publish_download_state_scoped(id, state, Some(library_id));
    }

    fn publish_download_state_scoped(&self, id: i32, state: &str, library_id: Option<i32>) {
        self.events.publish(crate::events::AppEvent {
            kind: "download.state".to_owned(),
            data: serde_json::json!({ "id": id, "state": state }),
            permission: Some(unseenarr_core::permission::Permission::QueueRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// Detailed download progress event (docs/05-api.md), visible to `queue:read` holders.
    pub fn publish_download_progress_update(
        &self,
        id: i32,
        progress: f64,
        speed: i64,
        eta: Option<i64>,
        state: &str,
    ) {
        self.publish_download_progress_update_scoped(id, progress, speed, eta, state, None);
    }

    /// Detailed download progress event scoped to `library_id`.
    pub fn publish_download_progress_update_in_library(
        &self,
        id: i32,
        progress: f64,
        speed: i64,
        eta: Option<i64>,
        state: &str,
        library_id: i32,
    ) {
        self.publish_download_progress_update_scoped(
            id,
            progress,
            speed,
            eta,
            state,
            Some(library_id),
        );
    }

    fn publish_download_progress_update_scoped(
        &self,
        id: i32,
        progress: f64,
        speed: i64,
        eta: Option<i64>,
        state: &str,
        library_id: Option<i32>,
    ) {
        self.events.publish(crate::events::AppEvent {
            kind: "download.progress".to_owned(),
            data: serde_json::json!({
                "id": id,
                "progress": progress,
                "speed": speed,
                "eta": eta,
                "state": state,
            }),
            permission: Some(unseenarr_core::permission::Permission::QueueRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// Download state transition event (docs/05-api.md), visible to `queue:read` holders.
    pub fn publish_download_state_changed(&self, id: i32, old_state: &str, new_state: &str) {
        self.publish_download_state_changed_scoped(id, old_state, new_state, None);
    }

    /// Download state transition event scoped to `library_id`.
    pub fn publish_download_state_changed_in_library(
        &self,
        id: i32,
        old_state: &str,
        new_state: &str,
        library_id: i32,
    ) {
        self.publish_download_state_changed_scoped(id, old_state, new_state, Some(library_id));
    }

    fn publish_download_state_changed_scoped(
        &self,
        id: i32,
        old_state: &str,
        new_state: &str,
        library_id: Option<i32>,
    ) {
        self.events.publish(crate::events::AppEvent {
            kind: "download.state".to_owned(),
            data: serde_json::json!({
                "id": id,
                "oldState": old_state,
                "newState": new_state,
            }),
            permission: Some(unseenarr_core::permission::Permission::QueueRead),
            library_id,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }

    /// A background task changed status, visible to `system:tasks` holders.
    pub fn publish_task_status(&self, name: &str, status: &str) {
        self.events.publish(crate::events::AppEvent {
            kind: "task.status".to_owned(),
            data: serde_json::json!({ "name": name, "status": status }),
            permission: Some(unseenarr_core::permission::Permission::SystemTasks),
            library_id: None,
            target_user: None,
            target_user_or_permission: false,
            target_api_key: None,
        });
    }
    /// `db` must be migrated: the auth instance reads its tables.
    pub async fn new(
        db: DatabaseConnection,
        secret: &str,
        base_url: Option<&str>,
    ) -> AuthResult<Self> {
        // An invalid base URL must stop startup. `from_url` would
        // otherwise mount the app at the root.
        base_path::validate(base_url).map_err(AuthError::internal)?;
        let base_path = base_path::from_url(base_url);
        let trusted_proxies = audit::parse_trusted_proxies(
            std::env::var("UNSEENARR_TRUSTED_PROXIES").ok().as_deref(),
        )
        .map_err(|error| {
            AuthError::internal(format!("parse UNSEENARR_TRUSTED_PROXIES: {error}"))
        })?;
        let settings_overrides = db::settings::Overrides::from_env();
        let session_days = auth_settings::load_session_days(&db, &settings_overrides)
            .await
            .map_err(|error| AuthError::internal(format!("load auth.session_days: {error}")))?;
        let (auth, policy) =
            auth::build(db.clone(), secret, base_url, &trusted_proxies, session_days).await?;
        let disabled = db::users::disabled_ids(&db)
            .await
            .map_err(|error| AuthError::internal(format!("load disabled users: {error}")))?;
        for id in &disabled {
            policy.disable(id);
        }
        let indexer_history = crate::indexer_history::HistoryWriter::start(db.clone());
        let indexer_limits = crate::indexer_limits::Limiter::load(&db)
            .await
            .map_err(|error| AuthError::internal(format!("load indexer limits: {error}")))?;
        let state = Self {
            events: events::EventBus::new(),
            db,
            base_path,
            base_origin: base_url.and_then(base_path::origin),
            trusted_proxies,
            auth,
            policy,
            setup: setup::Setup::default(),
            secrets: db::secret::SecretKey::derive(secret),
            mcp_confirmation_key: mcp_confirm::derive_key(secret),
            mcp_confirmations: mcp_confirm::Outstanding::default(),
            mcp_confirmation_ttl: mcp_confirm::DEFAULT_TTL,
            http: unseenarr_core::http::OutboundClient::new()
                .map_err(|error| AuthError::internal(format!("build http client: {error}")))?,
            tmdb_base_url: unseenarr_core::tmdb::DEFAULT_BASE_URL.to_owned(),
            tvdb_base_url: unseenarr_core::tvdb::DEFAULT_BASE_URL.to_owned(),
            tvdb_cache: Arc::default(),
            opensubtitles_base_url: unseenarr_core::opensubtitles::DEFAULT_BASE_URL.to_owned(),
            subtitles_min_delay: unseenarr_core::opensubtitles::DEFAULT_MIN_DELAY,
            settings_overrides,
            logs_dir: std::env::temp_dir().join("unseenarr-logs-default"),
            backups_dir: std::env::temp_dir().join("unseenarr-backups-default"),
            search_cache: unseenarr_core::search::SearchCache::new(),
            grabs: grab::ProfileLocks::default(),
            import_in_flight: Arc::default(),
            import_runs: import_sources::RunSet::default(),
            compat_refresh: downloads::CompatRefreshGate::default(),
            live_status_cache: queue::LiveStatusCache::default(),
            started_at: db::now(),
            metrics: metrics::Metrics::new(),
            scheduler: None,
            shutdown: shutdown::ShutdownToken::new(),
            trash_source: unseenarr_core::trash::Source::default(),
            trash_sync: Arc::new(tokio::sync::Mutex::new(())),
            definitions_source: None,
            definitions_sync: Arc::new(tokio::sync::Mutex::new(())),
            indexer_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            indexer_pacers: crate::indexer_backoff::IndexerPacers::default(),
            indexer_caps: crate::indexer_caps::IndexerCapsCache::default(),
            indexer_history,
            indexer_limits,
            ai_chat: ai_chat::ChatBus::new(),
            ai_turns: ai_chat::TurnSet::default(),
            ai_budget: ai_settings::BudgetReservations::default(),
            cross_seed_trigger: crate::cross_seed::Trigger::default(),
        };
        db::proxies::apply_environment(&state.db, &state.secrets, &state.settings_overrides)
            .await
            .map_err(|error| AuthError::internal(format!("apply proxy environment: {error}")))?;
        Ok(state)
    }

    /// Sets where the TRaSH guide data is downloaded from.
    #[must_use]
    pub fn with_trash_source(mut self, source: unseenarr_core::trash::Source) -> Self {
        self.trash_source = source;
        self
    }

    /// Sets where definition updates are downloaded from. Tests use this to
    /// point the updater at a mock server.
    #[must_use]
    pub fn with_definitions_source(mut self, source: definitions::UpdateSource) -> Self {
        self.definitions_source = Some(source);
        self
    }

    /// Attaches the scheduler that run-now requests go through.
    #[must_use]
    pub fn with_scheduler(mut self, scheduler: Arc<scheduler::Scheduler>) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    /// Wakes the running scheduler loops so a changed task interval applies
    /// without waiting out the old sleep.
    pub(crate) fn reschedule_tasks(&self) {
        if let Some(scheduler) = &self.scheduler {
            scheduler.reschedule();
        }
    }

    /// Shares `token` as the shutdown signal for this state, its scheduler
    /// and its SSE streams. `main` creates one token and gives the same
    /// clone to the signal handler, so one cancellation reaches all three.
    #[must_use]
    pub fn with_shutdown(mut self, token: shutdown::ShutdownToken) -> Self {
        self.shutdown = token;
        self
    }

    /// Waits for tracked AI chat turns to record their interrupted error part
    /// after `shutdown` is cancelled.
    pub async fn drain_ai_turns(&self) {
        self.ai_turns.drain().await;
    }

    /// Writes the queued indexer limit counters before the runtime ends.
    pub async fn flush_indexer_limits(&self) {
        self.indexer_limits.flush().await;
    }

    /// Sets the directory used for reading and downloading daily log files.
    #[must_use]
    pub fn with_logs_dir(mut self, dir: PathBuf) -> Self {
        self.logs_dir = dir;
        self
    }

    /// Sets the directory that holds database backups.
    #[must_use]
    pub fn with_backups_dir(mut self, dir: PathBuf) -> Self {
        self.backups_dir = dir;
        self
    }

    /// Overrides the trusted proxies used to resolve the client address.
    /// Production reads `UNSEENARR_TRUSTED_PROXIES` in [`AppState::new`],
    /// which also gives the list to the auth rate limiter; this exists so
    /// tests can set it without the environment.
    #[must_use]
    pub fn with_trusted_proxies(mut self, trusted_proxies: Arc<[ipnet::IpNet]>) -> Self {
        self.trusted_proxies = trusted_proxies;
        self
    }
}

/// Reads an integer setting, preferring the environment override over the
/// settings table. A missing, unparsable or out-of-range value falls back to
/// `default`.
pub(crate) async fn bounded_i64_setting(
    state: &AppState,
    key: &str,
    min: i64,
    max: i64,
    default: i64,
) -> i64 {
    let value = if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse::<i64>().unwrap_or(default)
    } else {
        db::settings::get_i64(&state.db, key)
            .await
            .ok()
            .flatten()
            .unwrap_or(default)
    };
    if (min..=max).contains(&value) {
        value
    } else {
        default
    }
}

/// Like [`bounded_i64_setting`], but a database read error is returned
/// instead of falling back to `default`.
pub(crate) async fn bounded_i64_setting_checked(
    state: &AppState,
    key: &str,
    min: i64,
    max: i64,
    default: i64,
) -> Result<i64, Problem> {
    let value = if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse::<i64>().unwrap_or(default)
    } else {
        db::settings::get_i64(&state.db, key)
            .await
            .map_err(|error| {
                tracing::error!(%error, key, "read setting");
                Problem::internal()
            })?
            .unwrap_or(default)
    };
    Ok(if (min..=max).contains(&value) {
        value
    } else {
        default
    })
}

/// The library's extractors and router find the auth instance through this.
impl FromRef<AppState> for auth::Auth {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Unseenarr API"),
    components(schemas(
        Problem,
        release_search::FreeTextRelease,
        release_search::IndexerStreamEvent,
        release_search::SearchDoneEvent,
        release_search::LibraryMatch
    ))
)]
struct ApiDoc;

/// Every API route is registered here once with its access rule, so the
/// router, runtime enforcement and `x-permission` in OpenAPI cannot disagree.
pub fn routes() -> ApiRouter {
    ApiRouter::with_openapi(ApiDoc::openapi())
        .public(routes!(health::health))
        .public(routes!(setup::status, setup::create))
        .authenticated(routes!(me::me))
        .authenticated(routes!(me::change_password))
        .authenticated(routes!(events::stream_events))
        .authenticated(routes!(owner::transfer))
        .authenticated(routes!(roles::list_permissions))
        .authenticated(routes!(api_keys::list_own, api_keys::create_own))
        .authenticated(routes!(api_keys::revoke_own))
        .require(Permission::ApikeysManage, routes!(api_keys::list_all))
        .require(Permission::ApikeysManage, routes!(api_keys::revoke_any))
        .require(
            Permission::UsersManage,
            routes!(roles::list_assignable_roles),
        )
        .require(
            Permission::UsersManage,
            routes!(libraries::list_assignable_libraries),
        )
        .require(
            Permission::RolesManage,
            routes!(roles::list_roles, roles::create_role),
        )
        .require(
            Permission::RolesManage,
            routes!(roles::update_role, roles::delete_role),
        )
        .require(
            Permission::UsersManage,
            routes!(users::list_users, users::create_user),
        )
        .require(
            Permission::UsersManage,
            routes!(users::update_user, users::delete_user),
        )
        .require(Permission::UsersManage, routes!(users::reset_two_factor))
        .require(
            Permission::UsersManage,
            routes!(users::set_user_permissions),
        )
        .require(Permission::SystemAudit, routes!(audit::list))
        .require(Permission::SystemLogs, routes!(logs::list))
        .require(Permission::SystemLogs, routes!(logs::download))
        .require(Permission::SystemTasks, routes!(tasks::list, tasks::run))
        .require(Permission::SystemMetrics, routes!(metrics::endpoint))
        .require(
            Permission::SystemBackup,
            routes!(backups::list, backups::create),
        )
        .require(Permission::SystemBackup, routes!(backups::download))
        .require(
            Permission::SystemBackup,
            routes!(backups::delete, backups::restore_backup),
        )
        .require(Permission::ProfilesRead, routes!(profiles::list_profiles))
        .require(
            Permission::ProfilesManage,
            routes!(profiles::create_profile),
        )
        .require(Permission::ProfilesRead, routes!(profiles::get_profile))
        .require(
            Permission::ProfilesManage,
            routes!(profiles::update_profile, profiles::delete_profile),
        )
        .require(
            Permission::ProfilesRead,
            routes!(custom_formats::list_custom_formats),
        )
        .require(
            Permission::ProfilesManage,
            routes!(custom_formats::create_custom_format),
        )
        .require(
            Permission::ProfilesManage,
            routes!(custom_formats::import_custom_formats),
        )
        .require(
            Permission::ProfilesRead,
            routes!(custom_formats::export_custom_formats),
        )
        .require(
            Permission::ProfilesRead,
            routes!(custom_formats::test_custom_formats),
        )
        .require(
            Permission::ProfilesRead,
            routes!(custom_formats::get_custom_format),
        )
        .require(
            Permission::ProfilesRead,
            routes!(custom_formats::export_custom_format),
        )
        .require(
            Permission::ProfilesManage,
            routes!(
                custom_formats::update_custom_format,
                custom_formats::delete_custom_format
            ),
        )
        .require(Permission::ImportRun, routes!(library::scan))
        .require(Permission::ImportRun, routes!(library::adopt))
        .require(Permission::ImportRun, routes!(library::scan_shows))
        .require(Permission::ImportRun, routes!(library::adopt_shows))
        .require(Permission::ImportRun, routes!(library::rescan))
        .require(Permission::ImportRun, routes!(manual_import::scan_manual))
        .require(Permission::ImportRun, routes!(manual_import::import_manual))
        .require(
            Permission::ImportRun,
            routes!(import_sources::list_sources, import_sources::create_source),
        )
        .require(
            Permission::ImportRun,
            routes!(import_sources::test_source, import_sources::order_sources),
        )
        .require(
            Permission::ImportRun,
            routes!(import_sources::update_source, import_sources::delete_source),
        )
        .require(
            Permission::ImportRun,
            routes!(import_sources::preview_source),
        )
        .require(Permission::ImportRun, routes!(import_sources::run_source))
        .require(Permission::LibraryAdd, routes!(lookup::lookup))
        .require(
            Permission::LibraryRead,
            routes!(import_exclusions::list_exclusions),
        )
        .require(
            Permission::LibraryDelete,
            routes!(import_exclusions::delete_exclusion),
        )
        .require(Permission::LibraryAdd, routes!(lookup::lookup_shows))
        .require(Permission::LibraryRead, routes!(calendar::list_calendar))
        .require(Permission::LibraryRead, routes!(movies::list_movies))
        .require(Permission::LibraryAdd, routes!(movies::create_movie))
        .require(Permission::LibraryRead, routes!(movies::get_movie))
        .require(Permission::LibraryEdit, routes!(movies::update_movie))
        .require(Permission::LibraryEdit, routes!(movies::bulk_update_movies))
        .require(Permission::LibraryDelete, routes!(movies::delete_movie))
        .require(
            Permission::LibraryDelete,
            routes!(movies::bulk_delete_movies),
        )
        .require(Permission::LibraryAdd, routes!(movies::add_profile))
        .require(
            Permission::LibraryEdit,
            routes!(movies::make_primary_profile),
        )
        .require(Permission::LibraryDelete, routes!(movies::remove_profile))
        .require(Permission::LibraryRead, routes!(movies::list_files))
        .require(Permission::LibraryDelete, routes!(movies::delete_file))
        .require(Permission::LibraryEdit, routes!(organize::rename_movie))
        .require(Permission::LibraryEdit, routes!(organize::move_movie))
        .require(Permission::LibraryRead, routes!(shows::list_shows))
        .require(Permission::LibraryAdd, routes!(shows::create_show))
        .require(Permission::LibraryRead, routes!(shows::get_show))
        .require(Permission::LibraryEdit, routes!(shows::update_show))
        .require(Permission::LibraryEdit, routes!(shows::bulk_update_shows))
        .require(Permission::LibraryEdit, routes!(organize::rename_show))
        .require(Permission::LibraryEdit, routes!(organize::move_show))
        .require(
            Permission::LibraryEdit,
            routes!(shows::set_season_monitored),
        )
        .require(
            Permission::LibraryEdit,
            routes!(shows::set_episode_monitored),
        )
        .require(Permission::LibraryDelete, routes!(shows::delete_show))
        .require(Permission::LibraryDelete, routes!(shows::bulk_delete_shows))
        .require(
            Permission::LibraryEdit,
            routes!(shows::add_show_alias, shows::remove_show_alias),
        )
        .require(
            Permission::LibraryEdit,
            routes!(shows::remove_show_alias_by_title),
        )
        .require(Permission::LibraryAdd, routes!(shows::add_show_profile))
        .require(
            Permission::LibraryDelete,
            routes!(shows::remove_show_profile),
        )
        .require(Permission::LibraryRead, routes!(shows::list_episode_files))
        .require(Permission::LibraryEdit, routes!(shows::update_episode_file))
        .require(
            Permission::LibraryDelete,
            routes!(shows::delete_episode_file),
        )
        .require(
            Permission::SearchRun,
            routes!(release_search::search_options),
        )
        .require(
            Permission::SearchRun,
            routes!(release_search::search_releases),
        )
        .require(Permission::SearchRun, routes!(releases::search_movie))
        .require(
            Permission::SearchRun,
            routes!(tv_releases::search_episode_releases),
        )
        .require(
            Permission::SearchRun,
            routes!(tv_releases::search_season_releases),
        )
        .require(
            Permission::SearchRun,
            routes!(missing_search::search_show_now),
        )
        .require(
            Permission::SearchRun,
            routes!(missing_search::search_movie_now),
        )
        .require(Permission::LibraryRead, routes!(wanted::list_wanted))
        .require(Permission::SearchRun, routes!(wanted::search_wanted))
        .require(Permission::ReleaseGrab, routes!(grab::grab_release))
        .require(
            Permission::LibraryRead,
            routes!(subtitles::list_language_profiles),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(subtitles::create_language_profile),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(
                subtitles::update_language_profile,
                subtitles::delete_language_profile
            ),
        )
        .require(
            Permission::LibraryRead,
            routes!(subtitles::list_movie_subtitles),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(subtitles::set_movie_language_profile),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(subtitles::scan_subtitles),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(
                subtitles::search_movie_subtitles,
                subtitles::download_movie_subtitle,
                subtitles::delete_movie_subtitle
            ),
        )
        .require(
            Permission::LibraryRead,
            routes!(subtitles::list_show_subtitles),
        )
        .require(
            Permission::SubtitlesManage,
            routes!(
                subtitles::set_show_language_profile,
                subtitles::scan_show_subtitles,
                subtitles::search_episode_subtitles,
                subtitles::delete_episode_subtitle
            ),
        )
        // A second POST in the group above would fold two POST handlers
        // into one method router, which axum refuses.
        .require(
            Permission::SubtitlesManage,
            routes!(subtitles::download_episode_subtitle),
        )
        .require(Permission::LibraryRead, routes!(subtitles::get_settings))
        .require(
            Permission::SubtitlesManage,
            routes!(subtitles::update_settings),
        )
        .require(
            Permission::LibraryRead,
            routes!(collections::list_collections),
        )
        .require(
            Permission::LibraryRead,
            routes!(collections::get_collection),
        )
        .require(
            Permission::LibraryEdit,
            routes!(collections::update_collection),
        )
        .require(Permission::LibraryRead, routes!(tags::list_tags))
        .require(
            Permission::LibraryEdit,
            routes!(tags::create_tag, tags::update_tag, tags::delete_tag),
        )
        .require(
            Permission::ProfilesRead,
            routes!(quality_definitions::list_definitions),
        )
        .require(
            Permission::ProfilesManage,
            routes!(quality_definitions::update_definition),
        )
        .require(
            Permission::ProfilesManage,
            routes!(quality_definitions::update_definition_for_kind),
        )
        .require(Permission::ProfilesRead, routes!(trash_guides::list))
        .require(Permission::ProfilesManage, routes!(trash_guides::apply))
        .require(Permission::SystemTasks, routes!(trash_guides::sync_now))
        .require(Permission::SettingsRead, routes!(tmdb::get_settings))
        .require(Permission::SettingsManage, routes!(tmdb::update_settings))
        .require(Permission::SettingsRead, routes!(tvdb::get_settings))
        .require(Permission::SettingsManage, routes!(tvdb::update_settings))
        .require(
            Permission::SettingsRead,
            routes!(naming_settings::get_naming, naming_settings::preview_naming),
        )
        .require(
            Permission::SettingsManage,
            routes!(naming_settings::update_naming),
        )
        .require(
            Permission::SettingsRead,
            routes!(import_settings::get_import),
        )
        .require(
            Permission::SettingsManage,
            routes!(import_settings::update_import),
        )
        .require(
            Permission::SettingsRead,
            routes!(search_settings::get_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(search_settings::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(downloads_settings::get_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(downloads_settings::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(tasks_settings::get_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(tasks_settings::update_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(
                cross_seed_settings::get_settings,
                cross_seed_settings::update_settings
            ),
        )
        .require(Permission::SettingsRead, routes!(ai_settings::get_settings))
        .require(
            Permission::SettingsManage,
            routes!(ai_settings::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(requests_settings::get_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(requests_settings::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(recycle_bin::get_recycle_bin),
        )
        .require(
            Permission::SettingsManage,
            routes!(recycle_bin::update_recycle_bin),
        )
        .require(Permission::SettingsRead, routes!(backups::get_settings))
        .require(
            Permission::SettingsManage,
            routes!(backups::update_settings),
        )
        .require(Permission::SettingsRead, routes!(logs::get_settings))
        .require(Permission::SettingsManage, routes!(logs::update_settings))
        .require(Permission::SettingsRead, routes!(retention::get_settings))
        .require(
            Permission::SettingsManage,
            routes!(retention::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(scoring_settings::get_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(scoring_settings::update_settings),
        )
        .require(
            Permission::SettingsRead,
            routes!(notifications::list_targets),
        )
        .require(
            Permission::SettingsRead,
            routes!(notifications::get_delivery_settings),
        )
        .require(
            Permission::SettingsManage,
            routes!(
                notifications::create_target,
                notifications::update_target,
                notifications::delete_target,
                notifications::update_delivery_settings
            ),
        )
        .require(
            Permission::SettingsManage,
            routes!(notifications::test_target),
        )
        .require(Permission::SettingsRead, routes!(auth_settings::get_auth))
        .require(
            Permission::SettingsManage,
            routes!(auth_settings::update_auth),
        )
        .require(Permission::SettingsRead, routes!(proxy::list_proxies))
        .require(Permission::SettingsManage, routes!(proxy::create_proxy))
        .require(
            Permission::SettingsManage,
            routes!(proxy::update_proxy, proxy::delete_proxy),
        )
        .require(Permission::SettingsManage, routes!(proxy::test_proxy))
        .require(Permission::SettingsRead, routes!(libraries::list_libraries))
        .require(
            Permission::SettingsManage,
            routes!(libraries::create_library),
        )
        .require(
            Permission::SettingsManage,
            routes!(libraries::update_library, libraries::delete_library),
        )
        .require(
            Permission::SettingsManage,
            routes!(libraries::get_library_request_limits),
        )
        .require(
            Permission::SettingsManage,
            routes!(libraries::update_library_request_limits),
        )
        .require(
            Permission::SettingsRead,
            routes!(root_folders::list_root_folders),
        )
        .require(
            Permission::SettingsManage,
            routes!(compat_addresses::list_addresses),
        )
        .require(
            Permission::SettingsManage,
            routes!(compat_addresses::create_address),
        )
        .require(
            Permission::SettingsManage,
            routes!(
                compat_addresses::update_address,
                compat_addresses::delete_address
            ),
        )
        .require(
            Permission::LibraryEdit,
            routes!(root_folders::list_move_targets),
        )
        .require(
            Permission::SettingsManage,
            routes!(root_folders::create_root_folder),
        )
        .require(
            Permission::SettingsManage,
            routes!(
                root_folders::update_root_folder,
                root_folders::delete_root_folder
            ),
        )
        .require(Permission::SettingsManage, routes!(root_folders::browse))
        .require(Permission::IndexersRead, routes!(indexers::list_indexers))
        .require(
            Permission::IndexersRead,
            routes!(indexer_history::list_history),
        )
        .require(
            Permission::IndexersRead,
            routes!(indexer_history::statistics),
        )
        .require(
            Permission::IndexersManage,
            routes!(indexers::create_indexer),
        )
        .require(Permission::IndexersRead, routes!(indexers::get_indexer))
        .require(Permission::IndexersRead, routes!(definitions::list))
        .require(Permission::IndexersManage, routes!(definitions::sync_now))
        .require(Permission::IndexersManage, routes!(definitions::rollback))
        .require(Permission::SettingsRead, routes!(definitions::get_settings))
        .require(
            Permission::SettingsManage,
            routes!(definitions::update_settings),
        )
        .require(
            Permission::IndexersManage,
            routes!(indexers::update_indexer, indexers::delete_indexer),
        )
        .require(Permission::IndexersManage, routes!(indexers::test_indexer))
        .require(
            Permission::IndexersManage,
            routes!(indexers::bulk_update_indexers),
        )
        .require(
            Permission::IndexersManage,
            routes!(indexers::bulk_delete_indexers),
        )
        .require(Permission::IndexersManage, routes!(indexers::test_indexers))
        .require(
            Permission::IndexersManage,
            routes!(
                indexer_sync::list_apps,
                indexer_sync::create_app,
                indexer_sync::update_app,
                indexer_sync::delete_app
            ),
        )
        .require(Permission::IndexersManage, routes!(indexer_sync::sync_all))
        .require(Permission::IndexersManage, routes!(indexer_sync::sync_one))
        .require(
            Permission::IndexersManage,
            routes!(indexer_sync::takeover_preview, indexer_sync::takeover),
        )
        .require(
            Permission::IndexersManage,
            routes!(indexer_sync::get_settings, indexer_sync::update_settings),
        )
        .require(
            Permission::ClientsRead,
            routes!(download_clients::list_clients),
        )
        .require(
            Permission::ClientsManage,
            routes!(download_clients::create_client),
        )
        .require(
            Permission::ClientsManage,
            routes!(
                download_clients::update_client,
                download_clients::delete_client,
                download_clients::test_client
            ),
        )
        .require(Permission::QueueRead, routes!(queue::list_queue))
        .require(Permission::QueueRead, routes!(seeding::list_seeding))
        .require(
            Permission::QueueRead,
            routes!(cross_seeds::list_cross_seeds),
        )
        .require(
            Permission::QueueRead,
            routes!(cross_seeds::list_cross_seed_sources),
        )
        .require(
            Permission::SystemTasks,
            routes!(cross_seeds::scan_cross_seeds),
        )
        .require(Permission::QueueRead, routes!(history::list_history))
        .require(
            Permission::QueueManage,
            routes!(queue::remove_queue_item, queue::retry_queue_item),
        )
        .require(Permission::QueueManage, routes!(queue::match_queue_item))
        .require(Permission::QueueManage, routes!(manual_import::queue_files))
        .require(
            Permission::QueueManage,
            routes!(blocklist::list_blocklist, blocklist::remove_blocklist_item),
        )
        .require(
            Permission::RequestsCreate,
            routes!(requests::request_options),
        )
        .require(
            Permission::RequestsCreate,
            routes!(requests::lookup_request_target),
        )
        .require(
            Permission::RequestsCreate,
            routes!(requests::create_request),
        )
        .require(
            Permission::RequestsCreate,
            routes!(requests::list_my_requests),
        )
        .require(
            Permission::RequestsApprove,
            routes!(requests::list_requests),
        )
        .authenticated(routes!(requests::get_request))
        .require(
            Permission::RequestsCreate,
            routes!(requests::cancel_request),
        )
        .require(Permission::RequestsApprove, routes!(requests::deny_request))
        .require(
            Permission::RequestsApprove,
            routes!(requests::approve_request),
        )
        .require(
            Permission::RequestsApprove,
            routes!(requests::retry_fulfilment),
        )
        .require(Permission::AiManage, routes!(ai_providers::list_providers))
        .require(Permission::AiManage, routes!(ai_providers::create_provider))
        .require(Permission::AiManage, routes!(ai_providers::get_provider))
        .require(Permission::AiManage, routes!(ai_providers::update_provider))
        .require(Permission::AiManage, routes!(ai_providers::delete_provider))
        .require(Permission::AiManage, routes!(ai_providers::test_provider))
        .require(Permission::AiChat, routes!(ai_chat::list_threads))
        .require(Permission::AiChat, routes!(ai_chat::create_thread))
        .require(Permission::AiChat, routes!(ai_chat::get_thread))
        .require(Permission::AiChat, routes!(ai_chat::update_thread))
        .require(Permission::AiChat, routes!(ai_chat::delete_thread))
        .require(Permission::AiChat, routes!(ai_chat::post_message))
        .require(Permission::AiChat, routes!(ai_chat::stream_thread))
        .require(
            Permission::AiChat,
            routes!(ai_approvals::list_thread_approvals),
        )
        .require(Permission::AiChat, routes!(ai_approvals::approve_approval))
        .require(Permission::AiChat, routes!(ai_approvals::deny_approval))
        .require(
            Permission::AiManage,
            routes!(ai_approvals::list_pending_approvals),
        )
        .require(Permission::AiManage, routes!(ai_rules::list_rules))
        .require(Permission::AiManage, routes!(ai_rules::create_rule))
        .require(Permission::AiManage, routes!(ai_rules::get_rule))
        .require(Permission::AiManage, routes!(ai_rules::update_rule))
        .require(Permission::AiManage, routes!(ai_rules::delete_rule))
        .require(Permission::AiManage, routes!(ai_rules::list_rule_runs))
        .require(Permission::AiManage, routes!(ai_rules::run_rule))
        .require(Permission::AiManage, routes!(ai_rules::list_tools))
}

/// Every Radarr v3 compatibility route, registered once with its permission.
/// Not included in Unseenarr's OpenAPI document.
pub fn radarr_routes() -> compat::CompatRouter {
    radarr::routes()
}

/// Every Sonarr v3 compatibility route, registered once with its permission.
/// Not included in Unseenarr's OpenAPI document.
pub fn sonarr_routes() -> compat::CompatRouter {
    sonarr::routes()
}

/// The Radarr calendar feed route, outside `/api/v3` like upstream.
pub fn radarr_feed_routes() -> compat::CompatRouter {
    radarr_dashboard::feed_routes()
}

/// The Sonarr calendar feed route, outside `/api/v3` like upstream.
pub fn sonarr_feed_routes() -> compat::CompatRouter {
    sonarr_dashboard::feed_routes()
}

/// The OpenAPI document. `just gen` writes it to `openapi.json`.
pub fn openapi() -> utoipa::openapi::OpenApi {
    routes().into_openapi()
}

pub fn router(state: AppState) -> Router {
    let base_path = state.base_path.clone();
    let api = routes().into_router(&state);
    // The auth routes are the library's own; they are not in our OpenAPI
    // document.
    // `serialize_signup` is the outer layer: it takes the sign-up lock for
    // a public sign-up request before the audit layer and the library see
    // it (#321).
    let auth = state
        .auth
        .clone()
        .axum_router_with_state()
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            audit::auth_events,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::serialize_signup,
        ));
    let radarr = radarr_routes().into_service(&state);
    let radarr_fallback = radarr.clone();
    let sonarr = sonarr_routes().into_service(&state);
    let sonarr_fallback = sonarr.clone();
    let radarr_feed = radarr_feed_routes().into_service(&state);
    let radarr_feed_fallback = radarr_feed.clone();
    let sonarr_feed = sonarr_feed_routes().into_service(&state);
    let sonarr_feed_fallback = sonarr_feed.clone();
    let prowlarr_feeds = prowlarr_feed::routes();
    let prowlarr_api = prowlarr_api::service(&state);
    let prowlarr_api_fallback = prowlarr_api.clone();
    let mcp = mcp::router(&state);
    let web_state = state.clone();
    let named_state = state.clone();
    let app = api
        .nest("/api/auth", auth)
        .nest_service(radarr::API_BASE, radarr)
        .nest_service(sonarr::API_BASE, sonarr)
        .nest_service(radarr::FEED_BASE, radarr_feed)
        .nest_service(sonarr::FEED_BASE, sonarr_feed)
        .nest_service(prowlarr_api::API_BASE, prowlarr_api)
        .merge(prowlarr_feeds)
        .merge(mcp)
        .fallback(move |req: axum::extract::Request| {
            let radarr = radarr_fallback.clone();
            let sonarr = sonarr_fallback.clone();
            let radarr_feed = radarr_feed_fallback.clone();
            let sonarr_feed = sonarr_feed_fallback.clone();
            let prowlarr_api = prowlarr_api_fallback.clone();
            let named_state = named_state.clone();
            async move {
                let req = match compat::dispatch_prefix(req, prowlarr_api::API_BASE) {
                    Ok(rewritten) => {
                        return tower::ServiceExt::oneshot(prowlarr_api, rewritten)
                            .await
                            .unwrap_or_else(|never| match never {});
                    }
                    Err(req) => req,
                };
                let req = match compat::dispatch_prefix(req, radarr::FEED_BASE) {
                    Ok(rewritten) => {
                        return tower::ServiceExt::oneshot(radarr_feed, rewritten)
                            .await
                            .unwrap_or_else(|never| match never {});
                    }
                    Err(req) => req,
                };
                let req = match compat::dispatch_prefix(req, sonarr::FEED_BASE) {
                    Ok(rewritten) => {
                        return tower::ServiceExt::oneshot(sonarr_feed, rewritten)
                            .await
                            .unwrap_or_else(|never| match never {});
                    }
                    Err(req) => req,
                };
                let req = match compat_addresses::route_named(
                    req,
                    &named_state,
                    "radarr",
                    db::profiles::MOVIE,
                    "feed",
                    radarr_feed.clone(),
                )
                .await
                {
                    Ok(response) => return response,
                    Err(req) => req,
                };
                let req = match compat_addresses::route_named(
                    req,
                    &named_state,
                    "sonarr",
                    db::profiles::SHOW,
                    "feed",
                    sonarr_feed.clone(),
                )
                .await
                {
                    Ok(response) => return response,
                    Err(req) => req,
                };
                let req = match compat_addresses::route_named(
                    req,
                    &named_state,
                    "radarr",
                    db::profiles::MOVIE,
                    "api",
                    radarr.clone(),
                )
                .await
                {
                    Ok(response) => return response,
                    Err(req) => req,
                };
                let req = match compat_addresses::route_named(
                    req,
                    &named_state,
                    "sonarr",
                    db::profiles::SHOW,
                    "api",
                    sonarr.clone(),
                )
                .await
                {
                    Ok(response) => return response,
                    Err(req) => req,
                };
                let req = match compat::dispatch_prefix(req, radarr::API_BASE) {
                    Ok(rewritten) => {
                        return tower::ServiceExt::oneshot(radarr, rewritten)
                            .await
                            .unwrap_or_else(|never| match never {});
                    }
                    Err(req) => req,
                };
                match compat::dispatch_prefix(req, sonarr::API_BASE) {
                    Ok(rewritten) => tower::ServiceExt::oneshot(sonarr, rewritten)
                        .await
                        .unwrap_or_else(|never| match never {}),
                    Err(req) => {
                        web::serve(axum::extract::State(web_state.clone()), req.uri().clone()).await
                    }
                }
            }
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            setup::gate,
        ))
        .with_state(state.clone());
    // Request tracing and metrics wrap the whole app (issue #382): every
    // surface, the setup gate's 503s included, is counted and gets an
    // `x-request-id`. Cloned here because the root-health branch below
    // moves `state`.
    let trace_state = state.clone();
    let app = if base_path.is_empty() {
        app
    } else if "/api/v1/health".starts_with(base_path.as_str()) {
        // A degenerate prefix such as "/api" would overlap the root health
        // route; keep the plain nest there instead of merging a conflict.
        Router::new().nest(&base_path, app)
    } else {
        // Health also answers at the root, outside the prefix: the Docker
        // HEALTHCHECK probes the container port directly and must stay green
        // under a sub-path base URL (#377, docs/13-deployment.md). Every other
        // route stays under base_path only. The root route bypasses the setup
        // gate, which health already bypasses via OPEN_DURING_SETUP.
        let root_health = Router::new()
            .route("/api/v1/health", axum::routing::get(health::health))
            .with_state(state);
        Router::new().nest(&base_path, app).merge(root_health)
    };
    app.layer(axum::middleware::from_fn_with_state(
        trace_state,
        metrics::trace_requests,
    ))
}
