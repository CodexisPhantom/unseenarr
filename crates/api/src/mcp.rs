//! MCP server over Streamable HTTP at `/mcp` (ADR 0015, issue #520).
//!
//! The endpoint accepts only `Authorization: Bearer <key>`. Cookies and
//! `?apikey=` are not accepted here. Each call runs through the shared tool
//! executor with the key's `Caller`, and every call is audited with the key
//! id.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use db::settings::get_bool;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
    Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Value, json};
use tools::{ToolDef, ToolError, ToolExecutor, catalog};

use crate::AppState;
use crate::access::{ApiKeyRejection, Caller, caller_from_api_key};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;
use crate::tools::ApiToolExecutor;

/// Setting key in the `settings` table. On by default.
pub const ENABLED_KEY: &str = "mcp.enabled";

/// Whether MCP is enabled: the environment override wins over the settings
/// table, which wins over the default `true`.
pub async fn enabled(state: &AppState) -> Result<bool, Problem> {
    if let Some(raw) = state.settings_overrides.get(ENABLED_KEY) {
        return Ok(parse_enabled(raw.expose()));
    }
    get_bool(&state.db, ENABLED_KEY)
        .await
        .map(|stored| stored.unwrap_or(true))
        .map_err(|error| {
            tracing::error!(%error, "mcp.enabled setting");
            Problem::internal()
        })
}

fn parse_enabled(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// The `/mcp` route with bearer API key authentication and Origin and Host
/// validation.
pub fn router(state: &AppState) -> Router<AppState> {
    let executor = Arc::new(ApiToolExecutor::new(state.clone()));
    let server_state = state.clone();
    let service = StreamableHttpService::new(
        move || {
            Ok(McpServer {
                state: server_state.clone(),
                executor: executor.clone(),
            })
        },
        // Stateless: every request authenticates its own key and runs with
        // that Caller. There is no server-side session to bind to a key, cap
        // per key, or keep alive after the key is revoked.
        Arc::new(NeverSessionManager::default()),
        // The guard below validates Host and Origin against UNSEENARR_BASE_URL
        // (or the request Host) before rmcp sees the request.
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .disable_allowed_hosts()
            .disable_allowed_origins()
            .with_cancellation_token(state.shutdown.clone()),
    );
    Router::new()
        .route_service("/mcp", service)
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), guard))
}

async fn guard(
    State(state): State<AppState>,
    ip: ClientIp,
    mut request: Request,
    next: Next,
) -> Response {
    match enabled(&state).await {
        Ok(true) => {}
        Ok(false) => return Problem::not_found().into_response(),
        Err(problem) => return problem.into_response(),
    }
    if let Err(problem) = validate_host_and_origin(&state, request.uri(), request.headers()) {
        return problem.into_response();
    }
    let Some(key) = bearer_key(request.headers()) else {
        return Problem::unauthorized().into_response();
    };
    let caller = match caller_from_api_key(&state, key).await {
        Ok(caller) => caller,
        Err(ApiKeyRejection::Unauthorized) => return Problem::unauthorized().into_response(),
        Err(ApiKeyRejection::Internal) => return Problem::internal().into_response(),
    };
    request.extensions_mut().insert(caller);
    request.extensions_mut().insert(ip);
    next.run(request).await
}

fn bearer_key(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let mut parts = value.split_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer") || parts.next().is_some() || token.is_empty() {
        return None;
    }
    Some(token)
}

fn invalid_host() -> Problem {
    Problem::new(StatusCode::FORBIDDEN, "invalid_host", "Invalid host")
}

fn malformed_host() -> Problem {
    Problem::new(StatusCode::BAD_REQUEST, "invalid_host", "Invalid host")
}

fn invalid_origin() -> Problem {
    let mut problem = Problem::refused("invalid_origin", "Invalid origin");
    problem.detail = Some("request Origin does not match the expected origin".to_owned());
    problem
}

struct ParsedHost {
    raw: String,
    name: String,
    port: Option<u16>,
}

fn parse_request_host(uri: &Uri, headers: &HeaderMap) -> Result<ParsedHost, Problem> {
    if headers.get_all(header::HOST).iter().nth(1).is_some() {
        return Err(malformed_host());
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .or_else(|| uri.authority().map(|authority| authority.as_str()))
        .ok_or_else(malformed_host)?;
    if host
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '?' | '#'))
    {
        return Err(malformed_host());
    }
    let authority = host
        .parse::<axum::http::uri::Authority>()
        .map_err(|_| malformed_host())?;
    if authority.host().is_empty() {
        return Err(malformed_host());
    }
    Ok(ParsedHost {
        raw: host.to_owned(),
        name: normalize_host(authority.host()),
        port: authority.port_u16(),
    })
}

fn normalize_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn parse_origin(value: &str) -> Option<url::Url> {
    let url = url::Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || url.host_str().is_none()
    {
        return None;
    }
    Some(url)
}

fn validate_origin_header(headers: &HeaderMap) -> Result<Option<url::Url>, Problem> {
    if headers.get_all(header::ORIGIN).iter().nth(1).is_some() {
        return Err(invalid_origin());
    }
    let Some(value) = headers.get(header::ORIGIN) else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| invalid_origin())?;
    parse_origin(value).map(Some).ok_or_else(invalid_origin)
}

fn validate_host_and_origin(
    state: &AppState,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<(), Problem> {
    let host = parse_request_host(uri, headers)?;
    let origin = validate_origin_header(headers)?;

    if let Some(base_origin) = state.base_origin.as_deref() {
        let expected = url::Url::parse(base_origin).map_err(|_| Problem::internal())?;
        let expected_scheme = expected.scheme();
        let expected_host = expected
            .host_str()
            .map(normalize_host)
            .ok_or_else(Problem::internal)?;
        let expected_port = expected.port_or_known_default();
        let actual_port = host.port.or_else(|| default_port(expected_scheme));
        if host.name != expected_host || actual_port != expected_port {
            return Err(invalid_host());
        }
        if let Some(origin) = origin
            && origin.origin() != expected.origin()
        {
            return Err(invalid_origin());
        }
        return Ok(());
    }

    if let Some(origin) = origin {
        let expected = url::Url::parse(&format!("{}://{}", origin.scheme(), host.raw))
            .map_err(|_| invalid_origin())?;
        if origin.origin() != expected.origin() {
            return Err(invalid_origin());
        }
    }
    Ok(())
}

#[derive(Clone)]
struct McpServer {
    state: AppState,
    executor: Arc<ApiToolExecutor>,
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("unseenarr", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let caller = context_caller(&context)?;
        let tools = catalog()
            .visible_to(caller.permissions())
            .into_iter()
            .map(mcp_tool)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let caller = context_caller(&context)?;
        let ip = context_ip(&context);
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let Some(tool) = catalog().get(&name) else {
            audit(&self.state, &caller, &ip, "mcp.tool_denied", &name).await;
            return Err(unknown_tool(&name));
        };
        if let Some(permission) = tool.permission
            && !caller.has(permission)
        {
            audit(&self.state, &caller, &ip, "mcp.tool_denied", &name).await;
            return Ok(tool_error(format!("permission denied: `{permission}`")));
        }
        match self.executor.execute(&name, args, &caller).await {
            Ok(value) => {
                audit(&self.state, &caller, &ip, "mcp.tool_called", &name).await;
                Ok(CallToolResult::structured(value).into())
            }
            Err(ToolError::Forbidden) => {
                audit(&self.state, &caller, &ip, "mcp.tool_denied", &name).await;
                Ok(tool_error("permission denied".to_owned()))
            }
            Err(ToolError::UnknownTool(_)) => {
                audit(&self.state, &caller, &ip, "mcp.tool_denied", &name).await;
                Err(unknown_tool(&name))
            }
            Err(error) => {
                audit(&self.state, &caller, &ip, "mcp.tool_called", &name).await;
                Ok(tool_error(error.to_string()))
            }
        }
    }
}

fn mcp_tool(tool: ToolDef) -> Tool {
    let schema: JsonObject = match tool.input_schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    Tool::new(tool.name, tool.description, Arc::new(schema))
}

fn context_parts(context: &RequestContext<RoleServer>) -> Option<&Parts> {
    context.extensions.get::<Parts>()
}

fn context_caller(context: &RequestContext<RoleServer>) -> Result<Caller, McpError> {
    context_parts(context)
        .and_then(|parts| parts.extensions.get::<Caller>())
        .cloned()
        .ok_or_else(|| McpError::internal_error("missing MCP caller", None))
}

fn context_ip(context: &RequestContext<RoleServer>) -> ClientIp {
    context_parts(context)
        .and_then(|parts| parts.extensions.get::<ClientIp>())
        .cloned()
        .unwrap_or_default()
}

fn unknown_tool(name: &str) -> McpError {
    McpError::new(
        ErrorCode::METHOD_NOT_FOUND,
        format!("unknown tool `{name}`"),
        None,
    )
}

fn tool_error(message: String) -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(message)]).into()
}

const MAX_AUDIT_TOOL_NAME_CHARS: usize = 128;

fn audit_tool_name(name: &str) -> &str {
    match name.char_indices().nth(MAX_AUDIT_TOOL_NAME_CHARS) {
        Some((end, _)) => &name[..end],
        None => name,
    }
}

async fn audit(state: &AppState, caller: &Caller, ip: &ClientIp, action: &'static str, tool: &str) {
    let tool = audit_tool_name(tool);
    let actor = Actor::of(state, caller).await;
    let event = Event::new(action)
        .target("tool", tool)
        .data(json!({ "tool": tool }));
    record(state, &actor, ip, event).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_parses_false_values() {
        for raw in ["false", "FALSE", "0", "no", "off", " false "] {
            assert!(!parse_enabled(raw), "{raw}");
        }
        for raw in ["true", "1", "yes", ""] {
            assert!(parse_enabled(raw), "{raw}");
        }
    }

    #[test]
    fn bearer_requires_the_bearer_scheme_and_one_token() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
        assert_eq!(bearer_key(&headers), Some("secret"));
        headers.insert(header::AUTHORIZATION, "bearer secret".parse().unwrap());
        assert_eq!(bearer_key(&headers), Some("secret"));
        headers.insert(header::AUTHORIZATION, "Basic secret".parse().unwrap());
        assert_eq!(bearer_key(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer".parse().unwrap());
        assert_eq!(bearer_key(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer a b".parse().unwrap());
        assert_eq!(bearer_key(&headers), None);
        headers.remove(header::AUTHORIZATION);
        assert_eq!(bearer_key(&headers), None);

        headers.append(header::AUTHORIZATION, "Bearer first".parse().unwrap());
        headers.append(header::AUTHORIZATION, "Bearer second".parse().unwrap());
        assert_eq!(bearer_key(&headers), None);
    }

    #[test]
    fn audit_tool_names_are_truncated_on_a_char_boundary() {
        assert_eq!(audit_tool_name("list_movies"), "list_movies");
        let ascii = "a".repeat(200);
        assert_eq!(audit_tool_name(&ascii), "a".repeat(128));
        let multibyte = "é".repeat(129);
        assert_eq!(audit_tool_name(&multibyte), "é".repeat(128));
    }

    #[tokio::test]
    async fn enabled_reads_the_override_first_and_defaults_to_true() {
        let (db, _dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        assert!(enabled(&state).await.unwrap());

        db::settings::set_bool(&state.db, ENABLED_KEY, false)
            .await
            .unwrap();
        assert!(!enabled(&state).await.unwrap());

        state.settings_overrides = db::settings::Overrides::from_vars([(
            db::settings::Overrides::var_name(ENABLED_KEY),
            "true".to_owned(),
        )]);
        assert!(enabled(&state).await.unwrap());
    }

    #[test]
    fn origin_parser_only_accepts_bare_http_origins() {
        assert!(parse_origin("https://unseenarr.example.com").is_some());
        assert!(parse_origin("http://unseenarr.test:8080").is_some());
        for bad in [
            "null",
            "https://unseenarr.example.com/path",
            "https://user@unseenarr.example.com",
            "ftp://unseenarr.example.com",
            "not a url",
        ] {
            assert!(parse_origin(bad).is_none(), "{bad}");
        }
    }
}
