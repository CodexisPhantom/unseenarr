//! Tool catalog shared by the AI agent and the MCP server (ADR 0015).

use std::fmt;
use std::sync::LazyLock;

use async_trait::async_trait;
use schemars::{JsonSchema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unseenarr_core::permission::{EffectivePermissions, Permission};

/// What a tool can do to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Read,
    Mutate,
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
                    description: "Remove an active download from the queue. removeFromClient defaults to true and deletes the item and its files from the download client. blocklist defaults to false. Needs approval before it runs and never auto-approves. MCP clients must confirm through elicitation.",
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
        _ => None,
    }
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
        for (name, permission) in [
            ("delete_movie", Permission::LibraryDelete),
            ("delete_show", Permission::LibraryDelete),
            ("delete_file", Permission::LibraryDelete),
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
}
