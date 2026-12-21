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
