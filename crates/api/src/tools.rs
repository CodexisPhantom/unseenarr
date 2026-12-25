//! Runs catalog tools through the `/api/v1` router in process (ADR 0015).

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tools::{
    GetCustomFormatInput, GetHealthInput, GetIndexerInput, GetMovieInput, GetQualityProfileInput,
    GetShowInput, ListCustomFormatsInput, ListHistoryInput, ListIndexersInput,
    ListLanguageProfilesInput, ListMovieSubtitlesInput, ListMoviesInput, ListMyRequestsInput,
    ListQualityDefinitionsInput, ListQualityProfilesInput, ListQueueInput, ListRequestsInput,
    ListShowSubtitlesInput, ListShowsInput, ToolDef, ToolError, ToolExecutor, catalog,
};
use tower::ServiceExt;
use unseenarr_core::http::MAX_RESPONSE_BYTES;

use crate::AppState;
use crate::access::Caller;

/// The `/api/v1` route that backs `tool`, with `{id}` where the executor
/// fills in an argument.
#[must_use]
pub fn backing_route(tool: &str) -> Option<(Method, &'static str)> {
    match tool {
        "list_movies" => Some((Method::GET, "/api/v1/movies")),
        "get_movie" => Some((Method::GET, "/api/v1/movies/{id}")),
        "list_shows" => Some((Method::GET, "/api/v1/shows")),
        "get_show" => Some((Method::GET, "/api/v1/shows/{id}")),
        "list_queue" => Some((Method::GET, "/api/v1/queue")),
        "list_history" => Some((Method::GET, "/api/v1/history")),
        "list_indexers" => Some((Method::GET, "/api/v1/indexers")),
        "get_indexer" => Some((Method::GET, "/api/v1/indexers/{id}")),
        "list_requests" => Some((Method::GET, "/api/v1/requests")),
        "list_my_requests" => Some((Method::GET, "/api/v1/me/requests")),
        "list_language_profiles" => Some((Method::GET, "/api/v1/language-profiles")),
        "list_movie_subtitles" => Some((Method::GET, "/api/v1/movies/{id}/subtitles")),
        "list_show_subtitles" => Some((Method::GET, "/api/v1/shows/{id}/subtitles")),
        "list_quality_profiles" => Some((Method::GET, "/api/v1/quality-profiles")),
        "get_quality_profile" => Some((Method::GET, "/api/v1/quality-profiles/{id}")),
        "list_custom_formats" => Some((Method::GET, "/api/v1/custom-formats")),
        "get_custom_format" => Some((Method::GET, "/api/v1/custom-formats/{id}")),
        "list_quality_definitions" => Some((Method::GET, "/api/v1/quality-definitions")),
        "get_health" => Some((Method::GET, "/api/v1/health")),
        _ => None,
    }
}

/// Runs tools on the API router with the caller attached.
#[derive(Clone)]
pub struct ApiToolExecutor {
    router: Router,
}

impl ApiToolExecutor {
    #[must_use]
    pub fn new(state: AppState) -> Self {
        let router = crate::routes().into_router(&state).with_state(state);
        Self { router }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        caller: &Caller,
        accept_degraded: bool,
    ) -> Result<Value, ToolError> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "unseenarr.internal")
            .body(Body::empty())
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        request.extensions_mut().insert(caller.clone());
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let status = response.status();
        let bytes = read_body(response.into_body(), MAX_RESPONSE_BYTES).await?;
        interpret_response(status, &bytes, accept_degraded)
    }
}

#[async_trait::async_trait]
impl ToolExecutor for ApiToolExecutor {
    type Caller = Caller;

    async fn execute(
        &self,
        name: &str,
        args: Value,
        caller: &Self::Caller,
    ) -> Result<Value, ToolError> {
        let tool = catalog()
            .get(name)
            .ok_or_else(|| ToolError::UnknownTool(name.to_owned()))?;
        if let Some(permission) = tool.permission
            && !caller.has(permission)
        {
            return Err(ToolError::Forbidden);
        }
        let (method, template) =
            backing_route(name).ok_or_else(|| ToolError::UnknownTool(name.to_owned()))?;
        let (path, accept_degraded) = match name {
            "list_movies" => {
                let _: ListMoviesInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "get_movie" => {
                let input: GetMovieInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_shows" => {
                let _: ListShowsInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "get_show" => {
                let input: GetShowInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_queue" => {
                let _: ListQueueInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "list_history" => {
                let input: ListHistoryInput = parse_args(args)?;
                let mut params = Vec::new();
                if let Some(movie_id) = input.movie_id {
                    params.push(("movieId", movie_id.to_string()));
                }
                if let Some(show_id) = input.show_id {
                    params.push(("showId", show_id.to_string()));
                }
                if let Some(episode_id) = input.episode_id {
                    params.push(("episodeId", episode_id.to_string()));
                }
                if let Some(event) = input.event {
                    params.push(("event", event));
                }
                if let Some(page) = input.page {
                    params.push(("page", page.to_string()));
                }
                if let Some(page_size) = input.page_size {
                    params.push(("pageSize", page_size.to_string()));
                }
                (format!("{template}{}", query(params)), false)
            }
            "list_indexers" => {
                let _: ListIndexersInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "get_indexer" => {
                let input: GetIndexerInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_requests" => {
                let _: ListRequestsInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "list_my_requests" => {
                let _: ListMyRequestsInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "list_language_profiles" => {
                let _: ListLanguageProfilesInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "list_movie_subtitles" => {
                let input: ListMovieSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_show_subtitles" => {
                let input: ListShowSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_quality_profiles" => {
                let _: ListQualityProfilesInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "get_quality_profile" => {
                let input: GetQualityProfileInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_custom_formats" => {
                let _: ListCustomFormatsInput = parse_args(args)?;
                (template.to_owned(), false)
            }
            "get_custom_format" => {
                let input: GetCustomFormatInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false)
            }
            "list_quality_definitions" => {
                let input: ListQualityDefinitionsInput = parse_args(args)?;
                let params = input
                    .media_kind
                    .map(|media_kind| vec![("mediaKind", media_kind)])
                    .unwrap_or_default();
                (format!("{template}{}", query(params)), false)
            }
            "get_health" => {
                let _: GetHealthInput = parse_args(args)?;
                (template.to_owned(), true)
            }
            _ => return Err(ToolError::UnknownTool(name.to_owned())),
        };
        self.request(method, &path, caller, accept_degraded).await
    }
}

/// The tools `caller` may use.
#[must_use]
pub fn catalog_for(caller: &Caller) -> Vec<ToolDef> {
    catalog().visible_to(caller.permissions())
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|error| ToolError::InvalidArguments(error.to_string()))
}

fn query(params: Vec<(&str, String)>) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, &value);
    }
    format!("?{}", serializer.finish())
}

async fn read_body(body: Body, limit: usize) -> Result<Bytes, ToolError> {
    to_bytes(body, limit)
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))
}

#[derive(Deserialize)]
struct ProblemBody {
    code: String,
    #[serde(default)]
    title: String,
    detail: Option<String>,
}

fn interpret_response(
    status: StatusCode,
    bytes: &[u8],
    accept_degraded: bool,
) -> Result<Value, ToolError> {
    if status.is_success() {
        return serde_json::from_slice(bytes).map_err(|error| ToolError::Failed(error.to_string()));
    }
    if accept_degraded && status == StatusCode::SERVICE_UNAVAILABLE {
        return serde_json::from_slice(bytes).map_err(|error| ToolError::Failed(error.to_string()));
    }
    match status {
        StatusCode::FORBIDDEN => Err(forbidden_error(bytes)),
        StatusCode::NOT_FOUND => Err(ToolError::NotFound),
        other => Err(ToolError::Failed(format!(
            "{} {}: {}",
            other.as_u16(),
            other.canonical_reason().unwrap_or("request failed"),
            String::from_utf8_lossy(bytes)
        ))),
    }
}

fn forbidden_error(bytes: &[u8]) -> ToolError {
    let Ok(problem) = serde_json::from_slice::<ProblemBody>(bytes) else {
        return ToolError::Forbidden;
    };
    if problem.code == "forbidden" {
        return ToolError::Forbidden;
    }
    let detail = problem.detail.unwrap_or(problem.title);
    ToolError::Failed(format!("{}: {detail}", problem.code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unseenarr_core::permission::EffectivePermissions;

    #[tokio::test]
    async fn execute_checks_the_caller_permission_before_the_router() {
        let executor = ApiToolExecutor {
            router: Router::new(),
        };
        let caller = Caller::new(
            "user-1",
            EffectivePermissions::new(false, ["queue:read"]),
            None,
            None,
        );
        assert_eq!(
            executor
                .execute("list_movies", serde_json::json!({}), &caller)
                .await,
            Err(ToolError::Forbidden)
        );
        assert_eq!(
            executor
                .execute("get_movie", serde_json::json!({ "id": 1 }), &caller)
                .await,
            Err(ToolError::Forbidden)
        );
    }

    #[tokio::test]
    async fn a_body_over_the_limit_fails() {
        let result = read_body(Body::from(vec![b'x'; 32]), 16).await;
        assert!(matches!(result, Err(ToolError::Failed(_))));
    }

    #[test]
    fn a_plain_permission_403_is_forbidden() {
        let body = serde_json::json!({
            "type": "https://unseenarr.invalid/problems/forbidden",
            "title": "Permission denied",
            "status": 403,
            "code": "forbidden",
            "detail": "missing permission `library:read`"
        });
        assert_eq!(
            interpret_response(StatusCode::FORBIDDEN, body.to_string().as_bytes(), false),
            Err(ToolError::Forbidden)
        );
    }

    #[test]
    fn another_403_carries_the_problem_code_and_detail() {
        let body = serde_json::json!({
            "type": "https://unseenarr.invalid/problems/two_factor_required",
            "title": "Two-factor authentication is required",
            "status": 403,
            "code": "two_factor_required",
            "detail": "set up an authenticator app or a passkey, then try again"
        });
        let error = interpret_response(StatusCode::FORBIDDEN, body.to_string().as_bytes(), false)
            .unwrap_err();
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("two_factor_required"), "{message}");
                assert!(message.contains("set up an authenticator app"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn a_degraded_health_report_is_only_accepted_for_health() {
        let body = serde_json::json!({ "status": "error", "database": "error" });
        let bytes = body.to_string();
        let bytes = bytes.as_bytes();
        assert_eq!(
            interpret_response(StatusCode::SERVICE_UNAVAILABLE, bytes, true),
            Ok(body.clone())
        );
        assert!(matches!(
            interpret_response(StatusCode::SERVICE_UNAVAILABLE, bytes, false),
            Err(ToolError::Failed(_))
        ));
    }
}
