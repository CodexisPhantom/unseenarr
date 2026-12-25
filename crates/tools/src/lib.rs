//! Tool catalog shared by the AI agent and the MCP server (ADR 0015).

use std::fmt;
use std::sync::LazyLock;

use async_trait::async_trait;
use schemars::{JsonSchema, SchemaGenerator};
use serde::Deserialize;
use serde_json::Value;
use unseenarr_core::permission::{EffectivePermissions, Permission};

/// What a tool can do to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Read,
    Mutate,
    Destructive,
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
