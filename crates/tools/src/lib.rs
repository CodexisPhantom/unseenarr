//! Tool catalog shared by the AI agent and the MCP server (ADR 0015).

use std::fmt;
use std::sync::LazyLock;

use async_trait::async_trait;
use schemars::{JsonSchema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use unseenarr_core::permission::{EffectivePermissions, Permission};

/// What a tool can do to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Read,
    Mutate,
    /// Destructive or security relevant: a call waits for a person, never
    /// auto-approves and an MCP client must confirm it through elicitation.
    Destructive,
}

impl Risk {
    /// Whether a call of this risk needs a person to approve it before it
    /// runs.
    #[must_use]
    pub const fn requires_approval(self) -> bool {
        matches!(self, Self::Mutate | Self::Destructive)
    }

    /// Whether a rule may run a tool of this risk without a person approving
    /// it. Only `mutate` tools may be auto-approved; `destructive` tools
    /// never are.
    #[must_use]
    pub const fn may_auto_approve(self) -> bool {
        matches!(self, Self::Mutate)
    }
}

/// One tool the server can run.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    /// The permission the backing route requires. `None` for a public route.
    pub permission: Option<Permission>,
    pub risk: Risk,
    pub input_schema: Value,
}

impl ToolDef {
    /// Whether a rule may auto-approve this tool. Destructive tools always
    /// wait for a person.
    #[must_use]
    pub const fn may_auto_approve(&self) -> bool {
        self.risk.may_auto_approve()
    }
}

/// Input of `list_movies`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMoviesInput {}

/// Input of `get_movie`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMovieInput {
    pub id: i32,
}

/// Input of `list_shows`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListShowsInput {}

/// Input of `get_show`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetShowInput {
    pub id: i32,
}

/// Input of `list_queue`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListQueueInput {}

/// Input of `list_history`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListHistoryInput {
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub episode_id: Option<i32>,
    pub event: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

/// Input of `list_indexers`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIndexersInput {}

/// Input of `get_indexer`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetIndexerInput {
    pub id: i32,
}

/// Input of `list_requests`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRequestsInput {}

/// Input of `list_my_requests`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMyRequestsInput {}

/// Input of `list_language_profiles`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLanguageProfilesInput {}

/// Input of `list_movie_subtitles`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMovieSubtitlesInput {
    pub id: i32,
}

/// Input of `list_show_subtitles`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListShowSubtitlesInput {
    pub id: i32,
}

/// Input of `list_quality_profiles`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListQualityProfilesInput {}

/// Input of `get_quality_profile`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetQualityProfileInput {
    pub id: i32,
}

/// Input of `list_custom_formats`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCustomFormatsInput {}

/// Input of `get_custom_format`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetCustomFormatInput {
    pub id: i32,
}

/// Input of `list_quality_definitions`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListQualityDefinitionsInput {
    /// `movie` (the default) or `show`.
    pub media_kind: Option<String>,
}

/// Input of `get_health`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetHealthInput {}

fn default_true() -> bool {
    true
}

/// When a movie counts as available for searching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum MinimumAvailability {
    Announced,
    InCinemas,
    #[default]
    Released,
}

impl MinimumAvailability {
    /// The wire value stored by the route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Announced => "announced",
            Self::InCinemas => "inCinemas",
            Self::Released => "released",
        }
    }
}

fn default_availability() -> MinimumAvailability {
    MinimumAvailability::Released
}

/// Input of `add_movie`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddMovieInput {
    pub tmdb_id: i32,
    pub root_folder_id: i32,
    /// One or more quality profiles. The first is the primary profile.
    pub quality_profile_ids: Vec<i32>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default = "default_availability")]
    pub minimum_availability: MinimumAvailability,
    #[serde(default)]
    pub tags: Vec<i32>,
    /// Search for the movie at once after adding it.
    #[serde(default)]
    pub search_on_add: bool,
}

/// Which record `set_monitored` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MonitoredTarget {
    Movie,
    Show,
}

/// Which kind of record a media request targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestTargetKind {
    Movie,
    Show,
}

impl RequestTargetKind {
    /// The wire value stored by the route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }
}

/// Input of `request_media`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestMediaInput {
    pub target_kind: RequestTargetKind,
    /// Required for a movie. For a show, `tmdbId` or `tvdbId` (or both) is
    /// required.
    #[serde(default)]
    pub tmdb_id: Option<i32>,
    /// Shows only.
    #[serde(default)]
    pub tvdb_id: Option<i32>,
    pub root_folder_id: i32,
    /// Optional quality profile of the target kind.
    #[serde(default)]
    pub quality_profile_id: Option<i32>,
    /// Optional message for the approver.
    #[serde(default)]
    pub message: Option<String>,
}

/// Input of `delete_movie`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteMovieInput {
    pub id: i32,
    /// Also delete the movie's folder on disk.
    #[serde(default)]
    pub delete_files: bool,
    /// Put the movie on the import exclusion list.
    #[serde(default)]
    pub add_import_exclusion: bool,
}

/// Input of `delete_show`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteShowInput {
    pub id: i32,
    /// Also delete the show's folder on disk.
    #[serde(default)]
    pub delete_files: bool,
    /// Put the show on the import exclusion list.
    #[serde(default)]
    pub add_import_exclusion: bool,
}

/// Input of `delete_file`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteFileInput {
    /// Movie id that owns the file.
    #[serde(alias = "id")]
    pub movie_id: i32,
    /// File id.
    pub file_id: i32,
}

/// Input of `set_monitored`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetMonitoredInput {
    /// The kind of record to change.
    pub target: MonitoredTarget,
    /// The movie or show id, depending on `target`.
    pub id: i32,
    pub monitored: bool,
}

/// Input of `grab_release`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GrabReleaseInput {
    /// Release id from a manual search.
    pub id: String,
}

/// Input of `remove_queue_item`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveQueueItemInput {
    /// Download id.
    pub id: i32,
    /// Also delete the item and its files from the download client. Defaults
    /// to `true`.
    #[serde(default = "default_true")]
    pub remove_from_client: bool,
    /// Add the release to the blocklist so it is not grabbed again.
    #[serde(default)]
    pub blocklist: bool,
}

/// Input of `retry_queue_item`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetryQueueItemInput {
    /// Download id.
    pub id: i32,
}

/// Input of `match_queue_item`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MatchQueueItemInput {
    /// Download id.
    pub id: i32,
    /// Movie the download's files belong to.
    pub movie_id: i32,
}

/// Input of `lookup_movies` and `lookup_shows`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookupInput {
    /// Text to search for, `tmdb:123`, `tvdb:123` or `imdb:tt0133093`.
    pub term: String,
}

fn default_all() -> String {
    "all".to_owned()
}

/// Input of `add_show`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddShowInput {
    /// TMDB id of the show. Required unless `tvdbId` is given.
    #[serde(default)]
    pub tmdb_id: Option<i32>,
    /// TVDB id of the show. Required unless `tmdbId` is given.
    #[serde(default)]
    pub tvdb_id: Option<i32>,
    pub root_folder_id: i32,
    /// Episode files sit in season folders. Defaults to `true`.
    #[serde(default = "default_true")]
    pub season_folder: bool,
    /// `standard`, `daily` or `anime`. Defaults to the type proposed from the
    /// show's metadata.
    #[serde(default)]
    pub series_type: Option<String>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    /// `all` or `none`. Defaults to `all`.
    #[serde(default = "default_all")]
    pub monitor_new_items: String,
    /// `all`, `future`, `missing` or `none`. Defaults to `all`.
    #[serde(default = "default_all")]
    pub monitor_option: String,
    /// One or more show quality profiles. The first is the primary profile.
    #[serde(default)]
    pub quality_profile_ids: Vec<i32>,
    #[serde(default)]
    pub tags: Vec<i32>,
    /// Search for missing episodes at once after adding the show.
    #[serde(default)]
    pub search_on_add: bool,
}

/// Input of `search_movie_releases`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchMovieReleasesInput {
    /// Movie id.
    #[serde(alias = "movieId")]
    pub id: i32,
    /// Movie profile attachment id. Defaults to the movie's primary profile.
    #[serde(default)]
    pub profile_id: Option<i32>,
}

/// Input of `search_episode_releases`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchEpisodeReleasesInput {
    /// Episode id.
    #[serde(alias = "id")]
    pub episode_id: i32,
    /// Show quality profile id. Defaults to the show's primary profile.
    #[serde(default)]
    pub profile_id: Option<i32>,
}

/// Input of `search_season_releases`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchSeasonReleasesInput {
    /// Show id.
    #[serde(alias = "id")]
    pub show_id: i32,
    pub season_number: i32,
    /// Show quality profile id. Defaults to the show's primary profile.
    #[serde(default)]
    pub profile_id: Option<i32>,
}

/// Input of `set_season_monitored`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetSeasonMonitoredInput {
    /// Show id.
    #[serde(alias = "id")]
    pub show_id: i32,
    pub season_number: i32,
    pub monitored: bool,
}

/// Input of `set_episode_monitored`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetEpisodeMonitoredInput {
    /// Show id.
    #[serde(alias = "id")]
    pub show_id: i32,
    pub episode_id: i32,
    pub monitored: bool,
}

/// Input of `deny_request`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DenyRequestInput {
    /// Request id.
    pub id: i32,
    /// Optional reason the requester can read on the request.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Input of `search_movie_subtitles`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchMovieSubtitlesInput {
    /// Movie id.
    #[serde(alias = "id")]
    pub movie_id: i32,
    /// Movie file id.
    pub file_id: i32,
    /// A language code such as `en` or `pt-BR`.
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub kind: Option<SubtitleKind>,
}

/// Input of `search_episode_subtitles`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchEpisodeSubtitlesInput {
    /// Show id.
    #[serde(alias = "id")]
    pub show_id: i32,
    /// Episode file id.
    pub file_id: i32,
    /// A language code such as `en` or `pt-BR`.
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub kind: Option<SubtitleKind>,
}

/// Input of `download_movie_subtitle`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadMovieSubtitleInput {
    /// Movie id.
    #[serde(alias = "id")]
    pub movie_id: i32,
    /// Movie file id.
    pub file_id: i32,
    /// The candidate's provider id from a search.
    pub provider_id: String,
    /// A language code such as `en` or `pt-BR`.
    pub language: String,
    pub kind: SubtitleKind,
}

/// Input of `download_episode_subtitle`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadEpisodeSubtitleInput {
    /// Show id.
    #[serde(alias = "id")]
    pub show_id: i32,
    /// Episode file id.
    pub file_id: i32,
    /// The candidate's provider id from a search.
    pub provider_id: String,
    /// A language code such as `en` or `pt-BR`.
    pub language: String,
    pub kind: SubtitleKind,
}

/// Input of `update_collection`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateCollectionInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitored: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_folder_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_profile_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_availability: Option<MinimumAvailability>,
}

impl UpdateCollectionInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// An input without fields.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyInput {}

/// Input targeting one record by id.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdInput {
    pub id: i32,
}

/// One settings section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SettingsSection {
    Search,
    Downloads,
    Import,
    Naming,
    Scoring,
    Tasks,
    Requests,
    RecycleBin,
    Retention,
    Logs,
    Backup,
    NotificationsDelivery,
    Auth,
    Ai,
    Tmdb,
    Tvdb,
}

impl SettingsSection {
    /// The route path of the section.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Search => "/api/v1/settings/search",
            Self::Downloads => "/api/v1/settings/downloads",
            Self::Import => "/api/v1/settings/import",
            Self::Naming => "/api/v1/settings/naming",
            Self::Scoring => "/api/v1/settings/scoring",
            Self::Tasks => "/api/v1/settings/tasks",
            Self::Requests => "/api/v1/settings/requests",
            Self::RecycleBin => "/api/v1/settings/recycle-bin",
            Self::Retention => "/api/v1/settings/retention",
            Self::Logs => "/api/v1/settings/logs",
            Self::Backup => "/api/v1/settings/backup",
            Self::NotificationsDelivery => "/api/v1/settings/notifications/delivery",
            Self::Auth => "/api/v1/settings/auth",
            Self::Ai => "/api/v1/settings/ai",
            Self::Tmdb => "/api/v1/settings/tmdb",
            Self::Tvdb => "/api/v1/settings/tvdb",
        }
    }

    /// The input property that names the section.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Downloads => "downloads",
            Self::Import => "import",
            Self::Naming => "naming",
            Self::Scoring => "scoring",
            Self::Tasks => "tasks",
            Self::Requests => "requests",
            Self::RecycleBin => "recycleBin",
            Self::Retention => "retention",
            Self::Logs => "logs",
            Self::Backup => "backup",
            Self::NotificationsDelivery => "notificationsDelivery",
            Self::Auth => "auth",
            Self::Ai => "ai",
            Self::Tmdb => "tmdb",
            Self::Tvdb => "tvdb",
        }
    }
}

/// Input of `get_settings`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetSettingsInput {
    pub section: SettingsSection,
}

macro_rules! settings_section {
    ($(#[$meta:meta])* $name:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        pub struct $name {
            $(
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: $ty,
            )*
        }
    };
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

settings_section!(
    /// Fields of the search settings.
    SearchSettingsFields {
        minimum_seeders: Option<i64>,
        missing_run_limit: Option<i64>,
        missing_search_delay_ms: Option<i64>,
        rank_automatic_indexers: Option<bool>,
    }
);

settings_section!(
    /// Fields of the download settings.
    DownloadsSettingsFields {
        stalled_timeout_minutes: Option<i64>,
        compat_refresh_interval_seconds: Option<i64>,
    }
);

settings_section!(
    /// Fields of the import settings.
    ImportSettingsFields {
        use_hardlinks: Option<bool>,
        skip_free_space_check: Option<bool>,
        extra_file_extensions: Option<String>,
        request_timeout_seconds: Option<i64>,
    }
);

settings_section!(
    /// Fields of the naming settings.
    NamingSettingsFields {
        movie_folder: Option<String>,
        movie_file: Option<String>,
        rename_movies: Option<bool>,
        show_folder: Option<String>,
        season_folder: Option<String>,
        specials_folder: Option<String>,
        episode_standard: Option<String>,
        episode_daily: Option<String>,
        episode_anime: Option<String>,
        multi_episode_style: Option<String>,
        rename_episodes: Option<bool>,
        replace_illegal_characters: Option<bool>,
        colon_replacement: Option<String>,
    }
);

settings_section!(
    /// Fields of the scoring settings.
    ScoringSettingsFields {
        protocol_preference: Option<String>,
        retention_days: Option<i64>,
    }
);

settings_section!(
    /// Fields of the task settings.
    TaskSettingsFields {
        paused: Option<bool>,
        rss_sync_interval_minutes: Option<i64>,
        missing_search_interval_hours: Option<i64>,
        metadata_refresh_interval_hours: Option<i64>,
        subtitle_search_interval_hours: Option<i64>,
        disk_scan_interval_hours: Option<i64>,
        requests_expire_interval_hours: Option<i64>,
        trash_sync_interval_hours: Option<i64>,
    }
);

settings_section!(
    /// Fields of the request settings.
    RequestSettingsFields {
        max_open_per_user: Option<i64>,
        expiry_days: Option<i64>,
    }
);

settings_section!(
    /// Fields of the recycle bin settings.
    RecycleBinSettingsFields {
        retention_days: Option<i64>,
        cleanup_interval_hours: Option<i64>,
    }
);

settings_section!(
    /// Fields of the retention settings.
    RetentionSettingsFields {
        audit_log_retention_days: Option<i64>,
        history_retention_days: Option<i64>,
        chat_retention_days: Option<i64>,
    }
);

settings_section!(
    /// Fields of the log settings.
    LogSettingsFields {
        retention_days: Option<i64>,
    }
);

settings_section!(
    /// Fields of the backup settings.
    BackupSettingsFields {
        interval_hours: Option<i64>,
        retention: Option<i64>,
    }
);

settings_section!(
    /// Fields of the notification delivery settings.
    NotificationDeliverySettingsFields {
        delivery_interval_seconds: Option<i64>,
        max_attempts: Option<i64>,
        retry_seconds: Option<i64>,
    }
);

settings_section!(
    /// Fields of the auth settings.
    AuthSettingsFields {
        require_two_factor: Option<String>,
        session_days: Option<i64>,
    }
);

settings_section!(
    /// Fields of the AI settings.
    AiSettingsFields {
        daily_token_cap: Option<i64>,
        provider_timeout_seconds: Option<i64>,
        max_tool_iterations: Option<i64>,
        max_tool_calls_per_turn: Option<i64>,
        max_tokens_per_turn: Option<i64>,
    }
);

settings_section!(
    /// Fields of the TMDB settings. The API key is entered in the web interface.
    TmdbSettingsFields {
        language: Option<String>,
    }
);

settings_section!(
    /// Fields of the TVDB settings. The API key is entered in the web interface.
    TvdbSettingsFields {
        provider_order: Option<Vec<String>>,
    }
);

/// Input of `update_settings`. Exactly one section with at least one field.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateSettingsInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<DownloadsSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import: Option<ImportSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub naming: Option<NamingSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoring: Option<ScoringSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<TaskSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<RequestSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recycle_bin: Option<RecycleBinSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<LogSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications_delivery: Option<NotificationDeliverySettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<TmdbSettingsFields>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tvdb: Option<TvdbSettingsFields>,
}

impl UpdateSettingsInput {
    /// The single named section and its request body.
    pub fn selected(&self) -> Result<(SettingsSection, Value), ToolError> {
        let mut named: Vec<(SettingsSection, Value)> = Vec::new();
        macro_rules! collect {
            ($field:ident, $section:expr) => {
                if let Some(fields) = &self.$field {
                    let body = serde_json::to_value(fields)
                        .map_err(|error| ToolError::Failed(error.to_string()))?;
                    named.push(($section, body));
                }
            };
        }
        collect!(search, SettingsSection::Search);
        collect!(downloads, SettingsSection::Downloads);
        collect!(import, SettingsSection::Import);
        collect!(naming, SettingsSection::Naming);
        collect!(scoring, SettingsSection::Scoring);
        collect!(tasks, SettingsSection::Tasks);
        collect!(requests, SettingsSection::Requests);
        collect!(recycle_bin, SettingsSection::RecycleBin);
        collect!(retention, SettingsSection::Retention);
        collect!(logs, SettingsSection::Logs);
        collect!(backup, SettingsSection::Backup);
        collect!(
            notifications_delivery,
            SettingsSection::NotificationsDelivery
        );
        collect!(auth, SettingsSection::Auth);
        collect!(ai, SettingsSection::Ai);
        collect!(tmdb, SettingsSection::Tmdb);
        collect!(tvdb, SettingsSection::Tvdb);
        if named.len() != 1 {
            return Err(ToolError::InvalidArguments(
                "update_settings must name exactly one settings section".to_owned(),
            ));
        }
        let (section, body) = match named.pop() {
            Some(entry) => entry,
            None => {
                return Err(ToolError::InvalidArguments(
                    "update_settings must name exactly one settings section".to_owned(),
                ));
            }
        };
        if body.as_object().is_none_or(|fields| fields.is_empty()) {
            return Err(ToolError::InvalidArguments(format!(
                "settings section `{}` must set at least one field",
                section.label()
            )));
        }
        Ok((section, body))
    }
}

/// Input of `update_subtitle_settings`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateSubtitleSettingsInput {
    /// `null` clears the default profile.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub default_profile_id: Option<Option<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_machine_translated: Option<bool>,
}

/// One entry of a quality profile's ordered quality list.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProfileItemInput {
    #[serde(rename_all = "camelCase")]
    Quality { quality_id: i32, allowed: bool },
    #[serde(rename_all = "camelCase")]
    Group {
        id: i32,
        name: String,
        quality_ids: Vec<i32>,
        allowed: bool,
    },
}

/// One custom format score in a quality profile.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormatScoreInput {
    pub custom_format_id: i32,
    pub score: i32,
}

/// Input of `create_quality_profile`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateQualityProfileInput {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_allowed: Option<bool>,
    pub cutoff: i32,
    pub items: Vec<ProfileItemInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_format_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_format_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_upgrade_format_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_preference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_scores: Option<Vec<FormatScoreInput>>,
}

/// Input of `update_quality_profile`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateQualityProfileInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_allowed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<i32>,
    /// Replaces the profile's ordered quality list, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ProfileItemInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_format_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_format_score: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_upgrade_format_score: Option<i32>,
    /// `null` clears the preference back to inheriting the global setting.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub protocol_preference: Option<Option<String>>,
    /// Replaces the profile's current format scores, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_scores: Option<Vec<FormatScoreInput>>,
}

fn body_without<T: Serialize>(value: &T, keys: &[&str]) -> Result<Value, ToolError> {
    let mut body =
        serde_json::to_value(value).map_err(|error| ToolError::Failed(error.to_string()))?;
    if let Some(map) = body.as_object_mut() {
        for key in keys {
            map.remove(*key);
        }
    }
    Ok(body)
}

impl UpdateQualityProfileInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// One field of a custom format specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpecificationFieldInput {
    pub name: String,
    pub value: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One condition of a custom format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CustomFormatSpecificationInput {
    #[serde(default)]
    pub name: String,
    pub implementation: String,
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default, deserialize_with = "deserialize_spec_fields")]
    pub fields: Vec<SpecificationFieldInput>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn deserialize_spec_fields<'de, D>(
    deserializer: D,
) -> Result<Vec<SpecificationFieldInput>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::Array(entries) => entries
            .into_iter()
            .map(|entry| serde_json::from_value(entry).map_err(serde::de::Error::custom))
            .collect(),
        Value::Object(entries) => Ok(entries
            .into_iter()
            .map(|(name, value)| SpecificationFieldInput {
                name,
                value,
                extra: Map::new(),
            })
            .collect()),
        _ => Err(serde::de::Error::custom(
            "fields must be a list of field objects or a map",
        )),
    }
}

/// Input of `create_custom_format`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateCustomFormatInput {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_custom_format_when_renaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specifications: Option<Vec<CustomFormatSpecificationInput>>,
}

/// Input of `update_custom_format`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateCustomFormatInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_custom_format_when_renaming: Option<bool>,
    /// Replaces the current specifications, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specifications: Option<Vec<CustomFormatSpecificationInput>>,
}

impl UpdateCustomFormatInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// Input of `test_custom_formats`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestCustomFormatsInput {
    pub release_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexer_flags: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_year: Option<i32>,
}

/// Input of `update_quality_definition`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateQualityDefinitionInput {
    pub quality_id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_size: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub preferred_size: Option<Option<f64>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub max_size: Option<Option<f64>>,
}

impl UpdateQualityDefinitionInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["qualityId", "mediaKind"])
    }
}

/// What a subtitle is for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleKind {
    Normal,
    Hi,
    Forced,
}

/// One wanted subtitle.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LanguageItemInput {
    pub language: String,
    pub kind: SubtitleKind,
}

/// Input of `create_language_profile`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateLanguageProfileInput {
    pub name: String,
    pub items: Vec<LanguageItemInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<i32>,
}

/// Input of `update_language_profile`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateLanguageProfileInput {
    pub id: i32,
    pub name: String,
    /// Replaces the current items, so send every entry.
    pub items: Vec<LanguageItemInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<i32>,
}

impl UpdateLanguageProfileInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// Input of `create_tag`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTagInput {
    pub label: String,
}

/// Input of `update_tag`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateTagInput {
    pub id: i32,
    pub label: String,
}

impl UpdateTagInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// The kind of a TRaSH guide item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrashGuideKind {
    CustomFormat,
    CfGroup,
    QualityProfile,
    QualitySize,
}

impl TrashGuideKind {
    /// The wire value stored by the route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CustomFormat => "custom_format",
            Self::CfGroup => "cf_group",
            Self::QualityProfile => "quality_profile",
            Self::QualitySize => "quality_size",
        }
    }
}

/// Which TRaSH guide tree an item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrashGuideMediaKind {
    Movie,
    Show,
}

impl TrashGuideMediaKind {
    /// The wire value stored by the route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }
}

/// The apply state of a TRaSH guide item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrashGuideState {
    NotApplied,
    Applied,
    Synced,
    UpdateAvailable,
    ChangedLocally,
}

impl TrashGuideState {
    /// The wire value stored by the route.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotApplied => "not_applied",
            Self::Applied => "applied",
            Self::Synced => "synced",
            Self::UpdateAvailable => "update_available",
            Self::ChangedLocally => "changed_locally",
        }
    }
}

/// Input of `list_trash_guides`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListTrashGuidesInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TrashGuideKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<TrashGuideMediaKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<TrashGuideState>,
    /// Case-insensitive part of the guide item name.
    #[serde(default, alias = "name", skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// One TRaSH guide item to apply.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyItemInput {
    pub kind: TrashGuideKind,
    pub trash_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_in_sync: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_profile_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<TrashGuideMediaKind>,
}

/// Input of `preview_trash_guides` and `apply_trash_guides`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyTrashGuidesInput {
    pub items: Vec<ApplyItemInput>,
}

/// Input of `update_indexer`. Connection details are entered in the web interface.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateIndexerInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replaces the current categories, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<i32>>,
    /// Replaces the current show categories, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tv_categories: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// The proxy for this indexer's traffic. `null` connects directly.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub proxy_id: Option<Option<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_delay_seconds: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_rss: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_automatic_search: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_interactive_search: Option<bool>,
    /// Replaces the current tags, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<i32>>,
}

impl UpdateIndexerInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// Input of `update_download_client`. Connection details are entered in the web interface.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateDownloadClientInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// Replaces the current tags, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<i32>>,
}

impl UpdateDownloadClientInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// Input of `update_notification`. The URL is entered in the web interface.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateNotificationInput {
    pub id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replaces the current events, so send every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl UpdateNotificationInput {
    /// The request body for the backing route.
    pub fn body(&self) -> Result<Value, ToolError> {
        body_without(self, &["id"])
    }
}

/// Input of `run_task`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunTaskInput {
    pub name: String,
}

/// Why a tool call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool(String),
    Forbidden,
    NotFound,
    InvalidArguments(String),
    Failed(String),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTool(name) => write!(f, "unknown tool `{name}`"),
            Self::Forbidden => f.write_str("permission denied"),
            Self::NotFound => f.write_str("not found"),
            Self::InvalidArguments(message) => write!(f, "invalid arguments: {message}"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ToolError {}

/// Runs a tool with the caller's permissions and audit identity.
#[async_trait]
pub trait ToolExecutor {
    type Caller: Send + Sync;

    async fn execute(
        &self,
        name: &str,
        args: Value,
        caller: &Self::Caller,
    ) -> Result<Value, ToolError>;
}

/// The tools the server ships with.
#[derive(Debug)]
pub struct Catalog {
    tools: Vec<ToolDef>,
}

impl Catalog {
    fn new() -> Self {
        Self {
            tools: vec![
                ToolDef {
                    name: "list_movies",
                    description: "List the movies visible to the caller, sorted by title.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListMoviesInput>(),
                },
                ToolDef {
                    name: "get_movie",
                    description: "Get one movie by its id.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetMovieInput>(),
                },
                ToolDef {
                    name: "list_shows",
                    description: "List the shows visible to the caller, sorted by title.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListShowsInput>(),
                },
                ToolDef {
                    name: "get_show",
                    description: "Get one show by its id, with its seasons and episodes.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetShowInput>(),
                },
                ToolDef {
                    name: "list_queue",
                    description: "List active downloads visible to the caller with progress and state.",
                    permission: Some(Permission::QueueRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListQueueInput>(),
                },
                ToolDef {
                    name: "list_history",
                    description: "List activity history rows visible to the caller, newest first.",
                    permission: Some(Permission::QueueRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListHistoryInput>(),
                },
                ToolDef {
                    name: "list_indexers",
                    description: "List the indexers without secrets.",
                    permission: Some(Permission::IndexersRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListIndexersInput>(),
                },
                ToolDef {
                    name: "get_indexer",
                    description: "Get one indexer by its id without secrets.",
                    permission: Some(Permission::IndexersRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetIndexerInput>(),
                },
                ToolDef {
                    name: "list_requests",
                    description: "List requests in the approver inbox for the caller's libraries.",
                    permission: Some(Permission::RequestsApprove),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListRequestsInput>(),
                },
                ToolDef {
                    name: "list_my_requests",
                    description: "List the caller's own media requests.",
                    permission: Some(Permission::RequestsCreate),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListMyRequestsInput>(),
                },
                ToolDef {
                    name: "list_language_profiles",
                    description: "List the subtitle language profiles.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListLanguageProfilesInput>(),
                },
                ToolDef {
                    name: "list_movie_subtitles",
                    description: "Get the language profile and subtitle files of a movie.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListMovieSubtitlesInput>(),
                },
                ToolDef {
                    name: "list_show_subtitles",
                    description: "Get the language profile and subtitle files of a show.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListShowSubtitlesInput>(),
                },
                ToolDef {
                    name: "list_quality_profiles",
                    description: "List the movie and show quality profiles.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListQualityProfilesInput>(),
                },
                ToolDef {
                    name: "get_quality_profile",
                    description: "Get one quality profile by its id.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetQualityProfileInput>(),
                },
                ToolDef {
                    name: "list_custom_formats",
                    description: "List the custom formats.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListCustomFormatsInput>(),
                },
                ToolDef {
                    name: "get_custom_format",
                    description: "Get one custom format by its id.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetCustomFormatInput>(),
                },
                ToolDef {
                    name: "list_quality_definitions",
                    description: "List quality size limits for a media kind.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListQualityDefinitionsInput>(),
                },
                ToolDef {
                    name: "get_health",
                    description: "Report the server version, database status and task counts.",
                    permission: None,
                    risk: Risk::Read,
                    input_schema: schema_of::<GetHealthInput>(),
                },
                ToolDef {
                    name: "add_movie",
                    description: "Add a movie to the library by its TMDB id. Needs approval before it runs.",
                    permission: Some(Permission::LibraryAdd),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<AddMovieInput>(),
                },
                ToolDef {
                    name: "set_monitored",
                    description: "Change whether a movie or show is monitored. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<SetMonitoredInput>(),
                },
                ToolDef {
                    name: "request_media",
                    description: "Create a media request for a movie or show. Needs approval before it runs.",
                    permission: Some(Permission::RequestsCreate),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<RequestMediaInput>(),
                },
                ToolDef {
                    name: "grab_release",
                    description: "Send a searched release to its download client. Needs approval before it runs.",
                    permission: Some(Permission::ReleaseGrab),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<GrabReleaseInput>(),
                },
                ToolDef {
                    name: "retry_queue_item",
                    description: "Retry the import of a download whose import failed. Needs approval before it runs.",
                    permission: Some(Permission::QueueManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<RetryQueueItemInput>(),
                },
                ToolDef {
                    name: "match_queue_item",
                    description: "Point a failed import at another movie and retry it. Needs approval before it runs.",
                    permission: Some(Permission::QueueManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<MatchQueueItemInput>(),
                },
                ToolDef {
                    name: "remove_queue_item",
                    description: "Remove an active download from the queue. removeFromClient defaults to true and deletes the item and its files from the download client. blocklist defaults to false. A download with an open seeding obligation answers 409 seeding_obligation and cannot be confirmed through this tool; confirm it in the web interface. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::QueueManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<RemoveQueueItemInput>(),
                },
                ToolDef {
                    name: "delete_movie",
                    description: "Remove a movie from the library. deleteFiles defaults to false and, when true, deletes the movie's folder from disk. addImportExclusion defaults to false. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::LibraryDelete),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<DeleteMovieInput>(),
                },
                ToolDef {
                    name: "delete_show",
                    description: "Remove a show from the library. deleteFiles defaults to false and, when true, deletes the show's folder from disk. addImportExclusion defaults to false. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::LibraryDelete),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<DeleteShowInput>(),
                },
                ToolDef {
                    name: "delete_file",
                    description: "Delete a movie's video file from disk and from the library. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::LibraryDelete),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<DeleteFileInput>(),
                },
                ToolDef {
                    name: "get_settings",
                    description: "Get one settings section.",
                    permission: Some(Permission::SettingsRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<GetSettingsInput>(),
                },
                ToolDef {
                    name: "update_settings",
                    description: "Change one settings section. Name exactly one section with at least one field. Secrets, connection URLs, usernames and host paths are entered in the web interface and are refused here. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SettingsManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<UpdateSettingsInput>(),
                },
                ToolDef {
                    name: "get_subtitle_settings",
                    description: "Get the subtitle settings without credentials.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "update_subtitle_settings",
                    description: "Change the subtitle settings. Credentials are entered in the web interface and are refused here. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<UpdateSubtitleSettingsInput>(),
                },
                ToolDef {
                    name: "create_quality_profile",
                    description: "Create a quality profile. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<CreateQualityProfileInput>(),
                },
                ToolDef {
                    name: "update_quality_profile",
                    description: "Change a quality profile. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateQualityProfileInput>(),
                },
                ToolDef {
                    name: "delete_quality_profile",
                    description: "Delete a quality profile that no movie or show uses. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "create_custom_format",
                    description: "Create a custom format. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<CreateCustomFormatInput>(),
                },
                ToolDef {
                    name: "update_custom_format",
                    description: "Change a custom format. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateCustomFormatInput>(),
                },
                ToolDef {
                    name: "delete_custom_format",
                    description: "Delete a custom format and remove its scores from every quality profile. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "test_custom_formats",
                    description: "Test a release name against the custom formats and quality profiles.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<TestCustomFormatsInput>(),
                },
                ToolDef {
                    name: "update_quality_definition",
                    description: "Change the size limits of one quality for a media kind. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateQualityDefinitionInput>(),
                },
                ToolDef {
                    name: "create_language_profile",
                    description: "Create a subtitle language profile. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<CreateLanguageProfileInput>(),
                },
                ToolDef {
                    name: "update_language_profile",
                    description: "Replace a subtitle language profile. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateLanguageProfileInput>(),
                },
                ToolDef {
                    name: "delete_language_profile",
                    description: "Delete a subtitle language profile that no movie uses. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_tags",
                    description: "List the tags.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "create_tag",
                    description: "Create a tag. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<CreateTagInput>(),
                },
                ToolDef {
                    name: "update_tag",
                    description: "Rename a tag. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateTagInput>(),
                },
                ToolDef {
                    name: "delete_tag",
                    description: "Delete a tag that nothing carries. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_trash_guides",
                    description: "List TRaSH guide items, filtered by kind, media kind, state and a case-insensitive name query.",
                    permission: Some(Permission::ProfilesRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<ListTrashGuidesInput>(),
                },
                ToolDef {
                    name: "preview_trash_guides",
                    description: "Preview the changes applying TRaSH guide items would make, without writing anything.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Read,
                    input_schema: schema_of::<ApplyTrashGuidesInput>(),
                },
                ToolDef {
                    name: "apply_trash_guides",
                    description: "Apply TRaSH guide items. Items the user changed locally are skipped; a person can overwrite them in the web interface. Needs approval before it runs.",
                    permission: Some(Permission::ProfilesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<ApplyTrashGuidesInput>(),
                },
                ToolDef {
                    name: "sync_trash_guides",
                    description: "Download the TRaSH guides and re-apply the items kept in sync. Needs approval before it runs.",
                    permission: Some(Permission::SystemTasks),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "update_indexer",
                    description: "Change an indexer. A connection URL and API key are entered in the web interface and are refused here. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::IndexersManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<UpdateIndexerInput>(),
                },
                ToolDef {
                    name: "delete_indexer",
                    description: "Delete an indexer. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::IndexersManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_download_clients",
                    description: "List the download clients without connection details or credentials.",
                    permission: Some(Permission::ClientsRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "update_download_client",
                    description: "Change a download client. Its URL, username, password, API key and remote or local path are entered in the web interface and are refused here. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::ClientsManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<UpdateDownloadClientInput>(),
                },
                ToolDef {
                    name: "delete_download_client",
                    description: "Delete a download client. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::ClientsManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_notifications",
                    description: "List the notification targets without URLs.",
                    permission: Some(Permission::SettingsRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "update_notification",
                    description: "Change a notification target. Its URL is entered in the web interface and is refused here. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SettingsManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<UpdateNotificationInput>(),
                },
                ToolDef {
                    name: "delete_notification",
                    description: "Delete a notification target. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SettingsManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_root_folders",
                    description: "List the root folders with their id, media kind, library id and only the last path component.",
                    permission: Some(Permission::SettingsRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "list_tasks",
                    description: "List the scheduled tasks and their last run status.",
                    permission: Some(Permission::SystemTasks),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "run_task",
                    description: "Start a scheduled task now. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::SystemTasks),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<RunTaskInput>(),
                },
                ToolDef {
                    name: "lookup_movies",
                    description: "Find movies on TMDB by title, TMDB id (`tmdb:603`) or IMDb id (`imdb:tt0133093`).",
                    permission: Some(Permission::LibraryAdd),
                    risk: Risk::Read,
                    input_schema: schema_of::<LookupInput>(),
                },
                ToolDef {
                    name: "lookup_shows",
                    description: "Find shows on the configured metadata providers by title, TMDB id (`tmdb:1396`), IMDb id (`imdb:tt0903747`) or TVDB id (`tvdb:81189`).",
                    permission: Some(Permission::LibraryAdd),
                    risk: Risk::Read,
                    input_schema: schema_of::<LookupInput>(),
                },
                ToolDef {
                    name: "add_show",
                    description: "Add a show to the library by its TMDB or TVDB id. Needs approval before it runs.",
                    permission: Some(Permission::LibraryAdd),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<AddShowInput>(),
                },
                ToolDef {
                    name: "search_movie_releases",
                    description: "Search the indexers for releases of a movie and score them against its quality profile.",
                    permission: Some(Permission::SearchRun),
                    risk: Risk::Read,
                    input_schema: schema_of::<SearchMovieReleasesInput>(),
                },
                ToolDef {
                    name: "search_episode_releases",
                    description: "Search the indexers for releases of an episode and score them against its quality profile.",
                    permission: Some(Permission::SearchRun),
                    risk: Risk::Read,
                    input_schema: schema_of::<SearchEpisodeReleasesInput>(),
                },
                ToolDef {
                    name: "search_season_releases",
                    description: "Search the indexers for releases of a season and score them against its quality profile.",
                    permission: Some(Permission::SearchRun),
                    risk: Risk::Read,
                    input_schema: schema_of::<SearchSeasonReleasesInput>(),
                },
                ToolDef {
                    name: "search_movie_now",
                    description: "Start the automatic missing search for a movie now, which can grab releases. Needs approval before it runs.",
                    permission: Some(Permission::SearchRun),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "search_show_now",
                    description: "Start the automatic missing search for a show now, which can grab releases. Needs approval before it runs.",
                    permission: Some(Permission::SearchRun),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "set_season_monitored",
                    description: "Change whether a season and all its episodes are monitored. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<SetSeasonMonitoredInput>(),
                },
                ToolDef {
                    name: "set_episode_monitored",
                    description: "Change whether an episode is monitored. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<SetEpisodeMonitoredInput>(),
                },
                ToolDef {
                    name: "approve_request",
                    description: "Approve a pending request and fulfil it through the normal add under the approver's `library:add`. Needs approval before it runs.",
                    permission: Some(Permission::RequestsApprove),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "deny_request",
                    description: "Deny a pending request, with an optional reason for the requester. Needs approval before it runs.",
                    permission: Some(Permission::RequestsApprove),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<DenyRequestInput>(),
                },
                ToolDef {
                    name: "cancel_request",
                    description: "Cancel one of the caller's own pending requests. Needs approval before it runs.",
                    permission: Some(Permission::RequestsCreate),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "list_blocklist",
                    description: "List the blocklisted releases visible to the caller, newest first.",
                    permission: Some(Permission::QueueManage),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "remove_blocklist_item",
                    description: "Remove a blocklist entry so its release can be grabbed again. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
                    permission: Some(Permission::QueueManage),
                    risk: Risk::Destructive,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "scan_movie_subtitles",
                    description: "Scan the movie's files for subtitle files next to them and record what is found. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "scan_show_subtitles",
                    description: "Scan the show's episode files for subtitle files next to them and record what is found. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<IdInput>(),
                },
                ToolDef {
                    name: "search_movie_subtitles",
                    description: "Search the subtitle provider for candidates of one movie file, best score first.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Read,
                    input_schema: schema_of::<SearchMovieSubtitlesInput>(),
                },
                ToolDef {
                    name: "search_episode_subtitles",
                    description: "Search the subtitle provider for candidates of one episode file, best score first.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Read,
                    input_schema: schema_of::<SearchEpisodeSubtitlesInput>(),
                },
                ToolDef {
                    name: "download_movie_subtitle",
                    description: "Download one searched subtitle candidate for a movie file. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<DownloadMovieSubtitleInput>(),
                },
                ToolDef {
                    name: "download_episode_subtitle",
                    description: "Download one searched subtitle candidate for an episode file. Needs approval before it runs.",
                    permission: Some(Permission::SubtitlesManage),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<DownloadEpisodeSubtitleInput>(),
                },
                ToolDef {
                    name: "list_collections",
                    description: "List the movie collections visible to the caller.",
                    permission: Some(Permission::LibraryRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
                ToolDef {
                    name: "update_collection",
                    description: "Change a collection's monitoring, defaults or minimum availability. Needs approval before it runs.",
                    permission: Some(Permission::LibraryEdit),
                    risk: Risk::Mutate,
                    input_schema: schema_of::<UpdateCollectionInput>(),
                },
                ToolDef {
                    name: "list_libraries",
                    description: "List the libraries visible to the caller.",
                    permission: Some(Permission::SettingsRead),
                    risk: Risk::Read,
                    input_schema: schema_of::<EmptyInput>(),
                },
            ],
        }
    }

    /// Every tool in the catalog.
    #[must_use]
    pub fn tools(&self) -> &[ToolDef] {
        &self.tools
    }

    /// Looks up one tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ToolDef> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// The tools a caller with `permissions` may use.
    #[must_use]
    pub fn visible_to(&self, permissions: &EffectivePermissions) -> Vec<ToolDef> {
        self.tools
            .iter()
            .filter(|tool| {
                tool.permission
                    .is_none_or(|permission| permissions.has(permission))
            })
            .cloned()
            .collect()
    }
}

fn schema_of<T: JsonSchema>() -> Value {
    SchemaGenerator::default()
        .into_root_schema_for::<T>()
        .to_value()
}

/// The built-in tool catalog.
#[must_use]
pub fn catalog() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> = LazyLock::new(Catalog::new);
    &CATALOG
}

/// The arguments of a mutating or destructive tool with omitted fields
/// replaced by their defaults. Returns `None` for an unknown tool or invalid
/// arguments. Stored arguments always keep the exact JSON the model sent.
#[must_use]
pub fn effective_arguments(name: &str, args: &Value) -> Option<Value> {
    match name {
        "add_movie" => serde_json::from_value::<AddMovieInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "set_monitored" => serde_json::from_value::<SetMonitoredInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "request_media" => serde_json::from_value::<RequestMediaInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "grab_release" => serde_json::from_value::<GrabReleaseInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "remove_queue_item" => serde_json::from_value::<RemoveQueueItemInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "retry_queue_item" => serde_json::from_value::<RetryQueueItemInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "match_queue_item" => serde_json::from_value::<MatchQueueItemInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "delete_movie" => serde_json::from_value::<DeleteMovieInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "delete_show" => serde_json::from_value::<DeleteShowInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "delete_file" => serde_json::from_value::<DeleteFileInput>(args.clone())
            .ok()
            .and_then(|input| serde_json::to_value(input).ok()),
        "update_settings" => effective::<UpdateSettingsInput>(args),
        "update_subtitle_settings" => effective::<UpdateSubtitleSettingsInput>(args),
        "create_quality_profile" => effective::<CreateQualityProfileInput>(args),
        "update_quality_profile" => effective::<UpdateQualityProfileInput>(args),
        "delete_quality_profile" => effective::<IdInput>(args),
        "create_custom_format" => effective::<CreateCustomFormatInput>(args),
        "update_custom_format" => effective::<UpdateCustomFormatInput>(args),
        "delete_custom_format" => effective::<IdInput>(args),
        "update_quality_definition" => effective::<UpdateQualityDefinitionInput>(args),
        "create_language_profile" => effective::<CreateLanguageProfileInput>(args),
        "update_language_profile" => effective::<UpdateLanguageProfileInput>(args),
        "delete_language_profile" => effective::<IdInput>(args),
        "create_tag" => effective::<CreateTagInput>(args),
        "update_tag" => effective::<UpdateTagInput>(args),
        "delete_tag" => effective::<IdInput>(args),
        "apply_trash_guides" => effective::<ApplyTrashGuidesInput>(args),
        "sync_trash_guides" => effective::<EmptyInput>(args),
        "update_indexer" => effective::<UpdateIndexerInput>(args),
        "delete_indexer" => effective::<IdInput>(args),
        "update_download_client" => effective::<UpdateDownloadClientInput>(args),
        "delete_download_client" => effective::<IdInput>(args),
        "update_notification" => effective::<UpdateNotificationInput>(args),
        "delete_notification" => effective::<IdInput>(args),
        "run_task" => effective::<RunTaskInput>(args),
        "add_show" => effective::<AddShowInput>(args),
        "search_movie_now" | "search_show_now" => effective::<IdInput>(args),
        "set_season_monitored" => effective::<SetSeasonMonitoredInput>(args),
        "set_episode_monitored" => effective::<SetEpisodeMonitoredInput>(args),
        "approve_request" | "cancel_request" => effective::<IdInput>(args),
        "deny_request" => effective::<DenyRequestInput>(args),
        "remove_blocklist_item" => effective::<IdInput>(args),
        "scan_movie_subtitles" | "scan_show_subtitles" => effective::<IdInput>(args),
        "download_movie_subtitle" => effective::<DownloadMovieSubtitleInput>(args),
        "download_episode_subtitle" => effective::<DownloadEpisodeSubtitleInput>(args),
        "update_collection" => effective::<UpdateCollectionInput>(args),
        _ => None,
    }
}

fn effective<T: serde::de::DeserializeOwned + Serialize>(args: &Value) -> Option<Value> {
    serde_json::from_value::<T>(args.clone())
        .ok()
        .and_then(|input| serde_json::to_value(input).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_get_finds_a_tool_by_name() {
        let movie = catalog().get("get_movie").expect("get_movie is listed");
        assert_eq!(movie.name, "get_movie");
        assert_eq!(movie.permission, Some(Permission::LibraryRead));
        assert!(catalog().get("no_such_tool").is_none());
    }

    #[test]
    fn visible_to_keeps_tools_without_a_permission() {
        let empty = EffectivePermissions::new(false, Vec::<&str>::new());
        let names: Vec<&str> = catalog()
            .visible_to(&empty)
            .iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, vec!["get_health"]);

        let reader = EffectivePermissions::new(false, ["library:read"]);
        let names: Vec<&str> = catalog()
            .visible_to(&reader)
            .iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "list_movies",
                "get_movie",
                "list_shows",
                "get_show",
                "list_language_profiles",
                "list_movie_subtitles",
                "list_show_subtitles",
                "get_health",
                "get_subtitle_settings",
                "list_tags",
                "list_collections",
            ]
        );
    }

    #[test]
    fn read_only_permissions_only_see_read_tools() {
        let readonly = EffectivePermissions::new(
            false,
            [
                "library:read",
                "queue:read",
                "indexers:read",
                "profiles:read",
            ],
        );
        for tool in catalog().visible_to(&readonly) {
            assert_eq!(tool.risk, Risk::Read, "tool {} is not read-only", tool.name);
        }
    }

    #[test]
    fn tool_error_display_is_plain_text() {
        assert_eq!(
            ToolError::UnknownTool("x".into()).to_string(),
            "unknown tool `x`"
        );
        assert_eq!(ToolError::Forbidden.to_string(), "permission denied");
        assert_eq!(ToolError::NotFound.to_string(), "not found");
        assert_eq!(
            ToolError::InvalidArguments("bad id".into()).to_string(),
            "invalid arguments: bad id"
        );
        assert_eq!(ToolError::Failed("boom".into()).to_string(), "boom");
    }

    #[test]
    fn get_movie_schema_requires_id() {
        let schema = &catalog().get("get_movie").unwrap().input_schema;
        let required = schema["required"].as_array().expect("required array");
        assert!(required.iter().any(|name| name == "id"), "schema: {schema}");
        assert_eq!(schema["properties"]["id"]["type"], "integer");
    }

    #[test]
    fn history_schema_uses_camel_case_query_fields() {
        let schema = &catalog().get("list_history").unwrap().input_schema;
        let properties = schema["properties"].as_object().expect("properties");
        for name in [
            "movieId",
            "showId",
            "episodeId",
            "event",
            "page",
            "pageSize",
        ] {
            assert!(properties.contains_key(name), "missing {name}: {schema}");
        }
    }

    #[test]
    fn mutating_tools_require_their_permission_and_approval() {
        let expected = [
            ("add_movie", Permission::LibraryAdd),
            ("set_monitored", Permission::LibraryEdit),
            ("request_media", Permission::RequestsCreate),
            ("grab_release", Permission::ReleaseGrab),
            ("retry_queue_item", Permission::QueueManage),
            ("match_queue_item", Permission::QueueManage),
            ("add_show", Permission::LibraryAdd),
            ("search_movie_now", Permission::SearchRun),
            ("search_show_now", Permission::SearchRun),
            ("set_season_monitored", Permission::LibraryEdit),
            ("set_episode_monitored", Permission::LibraryEdit),
            ("approve_request", Permission::RequestsApprove),
            ("deny_request", Permission::RequestsApprove),
            ("cancel_request", Permission::RequestsCreate),
            ("scan_movie_subtitles", Permission::SubtitlesManage),
            ("scan_show_subtitles", Permission::SubtitlesManage),
            ("download_movie_subtitle", Permission::SubtitlesManage),
            ("download_episode_subtitle", Permission::SubtitlesManage),
            ("update_collection", Permission::LibraryEdit),
        ];
        for (name, permission) in expected {
            let tool = catalog()
                .get(name)
                .unwrap_or_else(|| panic!("{name} is listed"));
            assert_eq!(tool.permission, Some(permission), "{name}");
            assert_eq!(tool.risk, Risk::Mutate, "{name}");
            assert!(tool.risk.requires_approval(), "{name}");
            assert!(tool.may_auto_approve(), "{name}");
        }
    }

    #[test]
    fn destructive_tools_never_auto_approve() {
        assert!(!Risk::Destructive.may_auto_approve());
        assert!(Risk::Destructive.requires_approval());
        assert!(!Risk::Read.requires_approval());
        assert!(!Risk::Read.may_auto_approve());
        let remove = catalog().get("remove_queue_item").unwrap();
        assert_eq!(remove.permission, Some(Permission::QueueManage));
        assert_eq!(remove.risk, Risk::Destructive);
        assert!(!remove.may_auto_approve());
        assert!(
            remove
                .description
                .contains("removeFromClient defaults to true")
        );
        assert!(remove.description.contains("409 seeding_obligation"));
        for (name, permission) in [
            ("delete_movie", Permission::LibraryDelete),
            ("delete_show", Permission::LibraryDelete),
            ("delete_file", Permission::LibraryDelete),
            ("remove_blocklist_item", Permission::QueueManage),
        ] {
            let tool = catalog()
                .get(name)
                .unwrap_or_else(|| panic!("{name} is listed"));
            assert_eq!(tool.permission, Some(permission), "{name}");
            assert_eq!(tool.risk, Risk::Destructive, "{name}");
            assert!(!tool.may_auto_approve(), "{name}");
        }
        let mut tool = catalog().get("set_monitored").unwrap().clone();
        tool.risk = Risk::Destructive;
        assert!(!tool.may_auto_approve());
    }

    #[test]
    fn destructive_tools_have_no_model_confirm_flag() {
        for name in [
            "remove_queue_item",
            "delete_movie",
            "delete_show",
            "delete_file",
            "update_settings",
            "update_subtitle_settings",
            "delete_quality_profile",
            "delete_custom_format",
            "delete_language_profile",
            "delete_tag",
            "update_indexer",
            "delete_indexer",
            "update_download_client",
            "delete_download_client",
            "update_notification",
            "delete_notification",
            "run_task",
            "remove_blocklist_item",
        ] {
            let schema = &catalog().get(name).unwrap().input_schema;
            let properties = schema["properties"].as_object().expect("properties");
            assert!(!properties.contains_key("confirm"), "{name}: {schema}");
            assert!(
                schema["additionalProperties"] == serde_json::json!(false),
                "{name}: {schema}"
            );
        }
    }

    #[test]
    fn effective_arguments_fill_defaults_without_changing_raw_input() {
        let raw = serde_json::json!({ "id": 7 });
        assert_eq!(
            effective_arguments("remove_queue_item", &raw),
            Some(serde_json::json!({
                "id": 7,
                "removeFromClient": true,
                "blocklist": false,
            }))
        );
        assert_eq!(raw, serde_json::json!({ "id": 7 }));
        assert_eq!(
            effective_arguments(
                "add_movie",
                &serde_json::json!({
                    "tmdbId": 603,
                    "rootFolderId": 1,
                    "qualityProfileIds": [2],
                })
            ),
            Some(serde_json::json!({
                "tmdbId": 603,
                "rootFolderId": 1,
                "qualityProfileIds": [2],
                "monitored": true,
                "minimumAvailability": "released",
                "tags": [],
                "searchOnAdd": false,
            }))
        );
        assert_eq!(
            effective_arguments("unknown_tool", &raw),
            None,
            "unknown tools have no effective arguments"
        );
        assert_eq!(
            effective_arguments("delete_movie", &json!({ "id": 7 })),
            Some(json!({
                "id": 7,
                "deleteFiles": false,
                "addImportExclusion": false,
            }))
        );
        assert_eq!(
            effective_arguments("delete_file", &json!({ "movieId": 7, "fileId": 9 })),
            Some(json!({ "movieId": 7, "fileId": 9 }))
        );
        assert_eq!(
            effective_arguments(
                "request_media",
                &json!({
                    "targetKind": "movie",
                    "tmdbId": 603,
                    "rootFolderId": 1,
                })
            ),
            Some(json!({
                "targetKind": "movie",
                "tmdbId": 603,
                "tvdbId": null,
                "rootFolderId": 1,
                "qualityProfileId": null,
                "message": null,
            }))
        );
        assert_eq!(
            effective_arguments(
                "add_show",
                &json!({
                    "tmdbId": 1396,
                    "rootFolderId": 1,
                })
            ),
            Some(json!({
                "tmdbId": 1396,
                "tvdbId": null,
                "rootFolderId": 1,
                "seasonFolder": true,
                "seriesType": null,
                "monitored": true,
                "monitorNewItems": "all",
                "monitorOption": "all",
                "qualityProfileIds": [],
                "tags": [],
                "searchOnAdd": false,
            }))
        );
        assert_eq!(
            effective_arguments(
                "set_season_monitored",
                &json!({ "showId": 1, "seasonNumber": 2, "monitored": false })
            ),
            Some(json!({ "showId": 1, "seasonNumber": 2, "monitored": false }))
        );
        assert_eq!(
            effective_arguments("deny_request", &json!({ "id": 4 })),
            Some(json!({ "id": 4, "reason": null }))
        );
        assert_eq!(
            effective_arguments("update_collection", &json!({ "id": 5, "monitored": true })),
            Some(json!({ "id": 5, "monitored": true }))
        );
    }

    #[test]
    fn destructive_inputs_reject_a_confirm_flag() {
        assert!(
            effective_arguments("delete_movie", &json!({ "id": 1, "confirm": true })).is_none()
        );
        let schema = &catalog().get("delete_movie").unwrap().input_schema;
        let required = schema["required"].as_array().expect("required array");
        assert!(required.iter().any(|name| name == "id"), "schema: {schema}");
    }

    #[test]
    fn add_movie_schema_uses_the_route_availability_enum() {
        let schema = &catalog().get("add_movie").unwrap().input_schema;
        let field = &schema["properties"]["minimumAvailability"];
        let alternatives = match field["$ref"].as_str() {
            Some(reference) => {
                let name = reference.rsplit('/').next().expect("definition name");
                schema["$defs"][name]["enum"]
                    .as_array()
                    .expect("availability enum")
            }
            None => field["enum"].as_array().expect("availability enum"),
        };
        let values: Vec<&str> = alternatives
            .iter()
            .map(|value| value.as_str().expect("string enum value"))
            .collect();
        assert_eq!(values, vec!["announced", "inCinemas", "released"]);
    }

    #[test]
    fn update_settings_schema_names_every_section_without_a_top_level_one_of() {
        let schema = &catalog().get("update_settings").unwrap().input_schema;
        assert!(schema.get("oneOf").is_none(), "{schema}");
        let properties = schema["properties"].as_object().expect("properties");
        for section in [
            "search",
            "downloads",
            "import",
            "naming",
            "scoring",
            "tasks",
            "requests",
            "recycleBin",
            "retention",
            "logs",
            "backup",
            "notificationsDelivery",
            "auth",
            "ai",
            "tmdb",
            "tvdb",
        ] {
            assert!(
                properties.contains_key(section),
                "missing {section}: {schema}"
            );
        }
        assert_eq!(schema["additionalProperties"], false, "{schema}");
    }

    #[test]
    fn update_settings_requires_one_non_empty_section_without_credentials() {
        let input: UpdateSettingsInput = serde_json::from_value(json!({
            "search": { "minimumSeeders": 5 }
        }))
        .unwrap();
        let (section, body) = input.selected().unwrap();
        assert_eq!(section, SettingsSection::Search);
        assert_eq!(body, json!({ "minimumSeeders": 5 }));
        assert_eq!(
            effective_arguments(
                "update_settings",
                &json!({
                    "search": { "minimumSeeders": 5 }
                })
            ),
            Some(json!({ "search": { "minimumSeeders": 5 } }))
        );

        for invalid in [
            json!({ "unknown": { "x": 1 } }),
            json!({ "tmdb": { "apiKey": "secret" } }),
            json!({ "search": { "url": "http://example.test" } }),
            json!({ "recycleBin": { "path": "/tmp" } }),
        ] {
            assert!(
                serde_json::from_value::<UpdateSettingsInput>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
        for invalid in [
            json!({ "search": { "minimumSeeders": 1 }, "downloads": { "stalledTimeoutMinutes": 1 } }),
            json!({ "search": {} }),
            json!({}),
        ] {
            let input: UpdateSettingsInput = serde_json::from_value(invalid.clone()).unwrap();
            assert!(
                matches!(input.selected(), Err(ToolError::InvalidArguments(_))),
                "{invalid}"
            );
        }
    }

    #[test]
    fn patch_inputs_keep_null_and_absent_distinct() {
        let update: UpdateQualityProfileInput =
            serde_json::from_value(json!({ "id": 3, "protocolPreference": null })).unwrap();
        assert_eq!(
            update.body().unwrap(),
            json!({ "protocolPreference": null })
        );
        let update: UpdateQualityProfileInput =
            serde_json::from_value(json!({ "id": 3, "name": "HD" })).unwrap();
        assert_eq!(update.body().unwrap(), json!({ "name": "HD" }));

        let definition: UpdateQualityDefinitionInput =
            serde_json::from_value(json!({ "qualityId": 7, "preferredSize": null })).unwrap();
        assert_eq!(definition.body().unwrap(), json!({ "preferredSize": null }));
        let definition: UpdateQualityDefinitionInput =
            serde_json::from_value(json!({ "qualityId": 7, "minSize": 1.0 })).unwrap();
        assert_eq!(definition.body().unwrap(), json!({ "minSize": 1.0 }));

        let subtitles: UpdateSubtitleSettingsInput =
            serde_json::from_value(json!({ "defaultProfileId": null })).unwrap();
        assert_eq!(
            serde_json::to_value(subtitles).unwrap(),
            json!({ "defaultProfileId": null })
        );
        let subtitles: UpdateSubtitleSettingsInput =
            serde_json::from_value(json!({ "minimumScore": 10 })).unwrap();
        assert_eq!(
            serde_json::to_value(subtitles).unwrap(),
            json!({ "minimumScore": 10 })
        );

        for invalid in [
            json!({ "apiKey": "secret" }),
            json!({ "username": "user" }),
            json!({ "password": "secret" }),
        ] {
            assert!(
                serde_json::from_value::<UpdateSubtitleSettingsInput>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn new_tools_declare_their_permission_and_risk() {
        let expected = [
            ("get_settings", Permission::SettingsRead, Risk::Read),
            (
                "update_settings",
                Permission::SettingsManage,
                Risk::Destructive,
            ),
            ("get_subtitle_settings", Permission::LibraryRead, Risk::Read),
            (
                "update_subtitle_settings",
                Permission::SubtitlesManage,
                Risk::Destructive,
            ),
            (
                "create_quality_profile",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            (
                "update_quality_profile",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            (
                "delete_quality_profile",
                Permission::ProfilesManage,
                Risk::Destructive,
            ),
            (
                "create_custom_format",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            (
                "update_custom_format",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            (
                "delete_custom_format",
                Permission::ProfilesManage,
                Risk::Destructive,
            ),
            ("test_custom_formats", Permission::ProfilesRead, Risk::Read),
            (
                "update_quality_definition",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            (
                "create_language_profile",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            (
                "update_language_profile",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            (
                "delete_language_profile",
                Permission::SubtitlesManage,
                Risk::Destructive,
            ),
            ("list_tags", Permission::LibraryRead, Risk::Read),
            ("create_tag", Permission::LibraryEdit, Risk::Mutate),
            ("update_tag", Permission::LibraryEdit, Risk::Mutate),
            ("delete_tag", Permission::LibraryEdit, Risk::Destructive),
            ("list_trash_guides", Permission::ProfilesRead, Risk::Read),
            (
                "preview_trash_guides",
                Permission::ProfilesManage,
                Risk::Read,
            ),
            (
                "apply_trash_guides",
                Permission::ProfilesManage,
                Risk::Mutate,
            ),
            ("sync_trash_guides", Permission::SystemTasks, Risk::Mutate),
            (
                "update_indexer",
                Permission::IndexersManage,
                Risk::Destructive,
            ),
            (
                "delete_indexer",
                Permission::IndexersManage,
                Risk::Destructive,
            ),
            ("list_download_clients", Permission::ClientsRead, Risk::Read),
            (
                "update_download_client",
                Permission::ClientsManage,
                Risk::Destructive,
            ),
            (
                "delete_download_client",
                Permission::ClientsManage,
                Risk::Destructive,
            ),
            ("list_notifications", Permission::SettingsRead, Risk::Read),
            (
                "update_notification",
                Permission::SettingsManage,
                Risk::Destructive,
            ),
            (
                "delete_notification",
                Permission::SettingsManage,
                Risk::Destructive,
            ),
            ("list_root_folders", Permission::SettingsRead, Risk::Read),
            ("list_tasks", Permission::SystemTasks, Risk::Read),
            ("run_task", Permission::SystemTasks, Risk::Destructive),
            ("lookup_movies", Permission::LibraryAdd, Risk::Read),
            ("lookup_shows", Permission::LibraryAdd, Risk::Read),
            ("add_show", Permission::LibraryAdd, Risk::Mutate),
            ("search_movie_releases", Permission::SearchRun, Risk::Read),
            ("search_episode_releases", Permission::SearchRun, Risk::Read),
            ("search_season_releases", Permission::SearchRun, Risk::Read),
            ("search_movie_now", Permission::SearchRun, Risk::Mutate),
            ("search_show_now", Permission::SearchRun, Risk::Mutate),
            (
                "set_season_monitored",
                Permission::LibraryEdit,
                Risk::Mutate,
            ),
            (
                "set_episode_monitored",
                Permission::LibraryEdit,
                Risk::Mutate,
            ),
            ("approve_request", Permission::RequestsApprove, Risk::Mutate),
            ("deny_request", Permission::RequestsApprove, Risk::Mutate),
            ("cancel_request", Permission::RequestsCreate, Risk::Mutate),
            ("list_blocklist", Permission::QueueManage, Risk::Read),
            (
                "remove_blocklist_item",
                Permission::QueueManage,
                Risk::Destructive,
            ),
            (
                "scan_movie_subtitles",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            (
                "scan_show_subtitles",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            (
                "search_movie_subtitles",
                Permission::SubtitlesManage,
                Risk::Read,
            ),
            (
                "search_episode_subtitles",
                Permission::SubtitlesManage,
                Risk::Read,
            ),
            (
                "download_movie_subtitle",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            (
                "download_episode_subtitle",
                Permission::SubtitlesManage,
                Risk::Mutate,
            ),
            ("list_collections", Permission::LibraryRead, Risk::Read),
            ("update_collection", Permission::LibraryEdit, Risk::Mutate),
            ("list_libraries", Permission::SettingsRead, Risk::Read),
        ];
        for (name, permission, risk) in expected {
            let tool = catalog()
                .get(name)
                .unwrap_or_else(|| panic!("{name} is listed"));
            assert_eq!(tool.permission, Some(permission), "{name}");
            assert_eq!(tool.risk, risk, "{name}");
        }
    }

    #[test]
    fn trash_guide_inputs_use_the_route_enums_and_refuse_force() {
        let resolved = |input: Value| serde_json::from_value::<ListTrashGuidesInput>(input).is_ok();
        assert!(resolved(json!({})));
        assert!(resolved(json!({
            "kind": "custom_format",
            "mediaKind": "movie",
            "state": "not_applied"
        })));
        for invalid in [
            json!({ "kind": "wrong" }),
            json!({ "mediaKind": "wrong" }),
            json!({ "state": "wrong" }),
        ] {
            assert!(!resolved(invalid.clone()), "{invalid}");
        }

        let apply = |input: Value| serde_json::from_value::<ApplyTrashGuidesInput>(input).is_ok();
        assert!(apply(json!({
            "items": [{ "kind": "quality_profile", "trashId": "x", "mediaKind": "show" }]
        })));
        for invalid in [
            json!({ "items": [{ "kind": "wrong", "trashId": "x" }] }),
            json!({ "items": [{ "kind": "custom_format", "trashId": "x", "mediaKind": "wrong" }] }),
            json!({ "items": [{ "kind": "custom_format", "trashId": "x", "force": true }] }),
        ] {
            assert!(!apply(invalid.clone()), "{invalid}");
        }

        let schema = &catalog().get("list_trash_guides").unwrap().input_schema;
        fn enum_values(field: &Value, schema: &Value) -> Vec<String> {
            if let Some(values) = field["enum"].as_array() {
                return values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect();
            }
            if let Some(reference) = field["$ref"].as_str() {
                let name = reference.rsplit('/').next().expect("definition name");
                return enum_values(&schema["$defs"][name], schema);
            }
            for key in ["anyOf", "oneOf"] {
                if let Some(alternatives) = field[key].as_array() {
                    return alternatives
                        .iter()
                        .flat_map(|alternative| enum_values(alternative, schema))
                        .collect();
                }
            }
            Vec::new()
        }
        let properties = &schema["properties"];
        assert_eq!(
            enum_values(&properties["kind"], schema),
            vec![
                "custom_format",
                "cf_group",
                "quality_profile",
                "quality_size"
            ]
        );
        assert_eq!(
            enum_values(&properties["mediaKind"], schema),
            vec!["movie", "show"]
        );
        assert_eq!(
            enum_values(&properties["state"], schema),
            vec![
                "not_applied",
                "applied",
                "synced",
                "update_available",
                "changed_locally"
            ]
        );
    }

    #[test]
    fn credential_fields_are_refused_by_connection_tool_inputs() {
        assert!(
            serde_json::from_value::<UpdateIndexerInput>(json!({ "id": 1, "url": "http://x" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateIndexerInput>(json!({ "id": 1, "apiKey": "x" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateDownloadClientInput>(
                json!({ "id": 1, "username": "x" })
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateDownloadClientInput>(
                json!({ "id": 1, "password": "x" })
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateDownloadClientInput>(
                json!({ "id": 1, "localPath": "/x" })
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateDownloadClientInput>(
                json!({ "id": 1, "remotePath": "/x" })
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateNotificationInput>(
                json!({ "id": 1, "url": "https://x" })
            )
            .is_err()
        );
    }
}
