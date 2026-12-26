//! Runs catalog tools through the `/api/v1` router in process (ADR 0015).

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tools::{
    AddMovieInput, DeleteFileInput, DeleteMovieInput, DeleteShowInput, GetCustomFormatInput,
    GetHealthInput, GetIndexerInput, GetMovieInput, GetQualityProfileInput, GetShowInput,
    GrabReleaseInput, ListCustomFormatsInput, ListHistoryInput, ListIndexersInput,
    ListLanguageProfilesInput, ListMovieSubtitlesInput, ListMoviesInput, ListMyRequestsInput,
    ListQualityDefinitionsInput, ListQualityProfilesInput, ListQueueInput, ListRequestsInput,
    ListShowSubtitlesInput, ListShowsInput, MatchQueueItemInput, MonitoredTarget,
    RemoveQueueItemInput, RequestMediaInput, RequestTargetKind, RetryQueueItemInput,
    SetMonitoredInput, ToolDef, ToolError, ToolExecutor, catalog,
};
use tower::ServiceExt;
use unseenarr_core::http::MAX_RESPONSE_BYTES;

use crate::AppState;
use crate::access::Caller;

/// Every `/api/v1` route that backs `tool`, with `{id}` where the executor
/// fills in an argument. A tool with a target kind has one route per kind;
/// every route needs the same permission the tool declares.
#[must_use]
pub fn backing_routes(tool: &str) -> Vec<(Method, &'static str)> {
    match tool {
        "list_movies" => vec![(Method::GET, "/api/v1/movies")],
        "get_movie" => vec![(Method::GET, "/api/v1/movies/{id}")],
        "list_shows" => vec![(Method::GET, "/api/v1/shows")],
        "get_show" => vec![(Method::GET, "/api/v1/shows/{id}")],
        "list_queue" => vec![(Method::GET, "/api/v1/queue")],
        "list_history" => vec![(Method::GET, "/api/v1/history")],
        "list_indexers" => vec![(Method::GET, "/api/v1/indexers")],
        "get_indexer" => vec![(Method::GET, "/api/v1/indexers/{id}")],
        "list_requests" => vec![(Method::GET, "/api/v1/requests")],
        "list_my_requests" => vec![(Method::GET, "/api/v1/me/requests")],
        "list_language_profiles" => vec![(Method::GET, "/api/v1/language-profiles")],
        "list_movie_subtitles" => vec![(Method::GET, "/api/v1/movies/{id}/subtitles")],
        "list_show_subtitles" => vec![(Method::GET, "/api/v1/shows/{id}/subtitles")],
        "list_quality_profiles" => vec![(Method::GET, "/api/v1/quality-profiles")],
        "get_quality_profile" => vec![(Method::GET, "/api/v1/quality-profiles/{id}")],
        "list_custom_formats" => vec![(Method::GET, "/api/v1/custom-formats")],
        "get_custom_format" => vec![(Method::GET, "/api/v1/custom-formats/{id}")],
        "list_quality_definitions" => vec![(Method::GET, "/api/v1/quality-definitions")],
        "get_health" => vec![(Method::GET, "/api/v1/health")],
        "add_movie" => vec![(Method::POST, "/api/v1/movies")],
        "set_monitored" => vec![
            (Method::PATCH, "/api/v1/movies/{id}"),
            (Method::PATCH, "/api/v1/shows/{id}"),
        ],
        "request_media" => vec![(Method::POST, "/api/v1/requests")],
        "grab_release" => vec![(Method::POST, "/api/v1/releases/grab")],
        "remove_queue_item" => vec![(Method::DELETE, "/api/v1/queue/{id}")],
        "retry_queue_item" => vec![(Method::POST, "/api/v1/queue/{id}/retry")],
        "match_queue_item" => vec![(Method::POST, "/api/v1/queue/{id}/match")],
        "delete_movie" => vec![(Method::DELETE, "/api/v1/movies/{id}")],
        "delete_show" => vec![(Method::DELETE, "/api/v1/shows/{id}")],
        "delete_file" => vec![(Method::DELETE, "/api/v1/movies/{id}/files/{fid}")],
        _ => Vec::new(),
    }
}

/// The first `/api/v1` route that backs `tool`, with `{id}` where the
/// executor fills in an argument.
#[must_use]
pub fn backing_route(tool: &str) -> Option<(Method, &'static str)> {
    backing_routes(tool).into_iter().next()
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
        body: Option<Value>,
    ) -> Result<Value, ToolError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "unseenarr.internal");
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(
                    serde_json::to_vec(&value)
                        .map_err(|error| ToolError::Failed(error.to_string()))?,
                )
            }
            None => Body::empty(),
        };
        let mut request = builder
            .body(body)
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
        let (path, accept_degraded, body) = match name {
            "list_movies" => {
                let _: ListMoviesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_movie" => {
                let input: GetMovieInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_shows" => {
                let _: ListShowsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_show" => {
                let input: GetShowInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_queue" => {
                let _: ListQueueInput = parse_args(args)?;
                (template.to_owned(), false, None)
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
                (format!("{template}{}", query(params)), false, None)
            }
            "list_indexers" => {
                let _: ListIndexersInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_indexer" => {
                let input: GetIndexerInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_requests" => {
                let _: ListRequestsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_my_requests" => {
                let _: ListMyRequestsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_language_profiles" => {
                let _: ListLanguageProfilesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_movie_subtitles" => {
                let input: ListMovieSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_show_subtitles" => {
                let input: ListShowSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_quality_profiles" => {
                let _: ListQualityProfilesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_quality_profile" => {
                let input: GetQualityProfileInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_custom_formats" => {
                let _: ListCustomFormatsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_custom_format" => {
                let input: GetCustomFormatInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_quality_definitions" => {
                let input: ListQualityDefinitionsInput = parse_args(args)?;
                let params = input
                    .media_kind
                    .map(|media_kind| vec![("mediaKind", media_kind)])
                    .unwrap_or_default();
                (format!("{template}{}", query(params)), false, None)
            }
            "get_health" => {
                let _: GetHealthInput = parse_args(args)?;
                (template.to_owned(), true, None)
            }
            "add_movie" => {
                let input: AddMovieInput = parse_args(args)?;
                let body = serde_json::json!({
                    "tmdbId": input.tmdb_id,
                    "rootFolderId": input.root_folder_id,
                    "qualityProfileIds": input.quality_profile_ids,
                    "monitored": input.monitored,
                    "minimumAvailability": input.minimum_availability.as_str(),
                    "tags": input.tags,
                    "searchOnAdd": input.search_on_add,
                });
                (template.to_owned(), false, Some(body))
            }
            "set_monitored" => {
                let input: SetMonitoredInput = parse_args(args)?;
                let template = match input.target {
                    MonitoredTarget::Movie => "/api/v1/movies/{id}",
                    MonitoredTarget::Show => "/api/v1/shows/{id}",
                };
                let path = template.replace("{id}", &input.id.to_string());
                let body = serde_json::json!({ "monitored": input.monitored });
                (path, false, Some(body))
            }
            "request_media" => {
                let input: RequestMediaInput = parse_args(args)?;
                let target_kind = match input.target_kind {
                    RequestTargetKind::Movie => "movie",
                    RequestTargetKind::Show => "show",
                };
                let mut body = serde_json::json!({
                    "targetKind": target_kind,
                    "rootFolderId": input.root_folder_id,
                });
                if let Some(tmdb_id) = input.tmdb_id {
                    body["tmdbId"] = serde_json::json!(tmdb_id);
                }
                if let Some(tvdb_id) = input.tvdb_id {
                    body["tvdbId"] = serde_json::json!(tvdb_id);
                }
                if let Some(quality_profile_id) = input.quality_profile_id {
                    body["qualityProfileId"] = serde_json::json!(quality_profile_id);
                }
                if let Some(message) = input.message {
                    body["message"] = serde_json::json!(message);
                }
                (template.to_owned(), false, Some(body))
            }
            "grab_release" => {
                let input: GrabReleaseInput = parse_args(args)?;
                let body = serde_json::json!({ "id": input.id });
                (template.to_owned(), false, Some(body))
            }
            "remove_queue_item" => {
                let input: RemoveQueueItemInput = parse_args(args)?;
                let params = vec![
                    ("removeFromClient", input.remove_from_client.to_string()),
                    ("blocklist", input.blocklist.to_string()),
                ];
                let path = format!(
                    "{}{}",
                    template.replace("{id}", &input.id.to_string()),
                    query(params)
                );
                (path, false, None)
            }
            "retry_queue_item" => {
                let input: RetryQueueItemInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "match_queue_item" => {
                let input: MatchQueueItemInput = parse_args(args)?;
                let body = serde_json::json!({ "movieId": input.movie_id });
                (
                    template.replace("{id}", &input.id.to_string()),
                    false,
                    Some(body),
                )
            }
            "delete_movie" => {
                let input: DeleteMovieInput = parse_args(args)?;
                let params = vec![
                    ("deleteFiles", input.delete_files.to_string()),
                    ("addImportExclusion", input.add_import_exclusion.to_string()),
                ];
                (
                    format!(
                        "{}{}",
                        template.replace("{id}", &input.id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "delete_show" => {
                let input: DeleteShowInput = parse_args(args)?;
                let params = vec![
                    ("deleteFiles", input.delete_files.to_string()),
                    ("addImportExclusion", input.add_import_exclusion.to_string()),
                ];
                (
                    format!(
                        "{}{}",
                        template.replace("{id}", &input.id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "delete_file" => {
                let input: DeleteFileInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.movie_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (path, false, None)
            }
            _ => return Err(ToolError::UnknownTool(name.to_owned())),
        };
        self.request(method, &path, caller, accept_degraded, body)
            .await
    }
}

/// The tools `caller` may use.
#[must_use]
pub fn catalog_for(caller: &Caller) -> Vec<ToolDef> {
    catalog().visible_to(caller.permissions())
}

/// Checks the typed arguments of a mutating or destructive tool before an
/// approval is stored, so a malformed call fails at once instead of waiting
/// for a person.
pub fn validate_arguments(name: &str, args: &Value) -> Result<(), ToolError> {
    match name {
        "add_movie" => {
            let input = parse_stored::<AddMovieInput>(args)?;
            if input.quality_profile_ids.is_empty() {
                return Err(ToolError::InvalidArguments(
                    "qualityProfileIds must hold at least one quality profile".to_owned(),
                ));
            }
            Ok(())
        }
        "set_monitored" => parse_stored::<SetMonitoredInput>(args).map(|_| ()),
        "request_media" => {
            let input = parse_stored::<RequestMediaInput>(args)?;
            match input.target_kind {
                RequestTargetKind::Movie => {
                    if input.tmdb_id.is_none() {
                        return Err(ToolError::InvalidArguments(
                            "tmdbId is required for a movie request".to_owned(),
                        ));
                    }
                    if input.tvdb_id.is_some() {
                        return Err(ToolError::InvalidArguments(
                            "tvdbId must be absent for a movie request".to_owned(),
                        ));
                    }
                }
                RequestTargetKind::Show => {
                    if input.tmdb_id.is_none() && input.tvdb_id.is_none() {
                        return Err(ToolError::InvalidArguments(
                            "one of tmdbId or tvdbId is required for a show request".to_owned(),
                        ));
                    }
                }
            }
            Ok(())
        }
        "grab_release" => parse_stored::<GrabReleaseInput>(args).map(|_| ()),
        "remove_queue_item" => parse_stored::<RemoveQueueItemInput>(args).map(|_| ()),
        "retry_queue_item" => parse_stored::<RetryQueueItemInput>(args).map(|_| ()),
        "match_queue_item" => parse_stored::<MatchQueueItemInput>(args).map(|_| ()),
        "delete_movie" => parse_stored::<DeleteMovieInput>(args).map(|_| ()),
        "delete_show" => parse_stored::<DeleteShowInput>(args).map(|_| ()),
        "delete_file" => parse_stored::<DeleteFileInput>(args).map(|_| ()),
        _ => Err(ToolError::UnknownTool(name.to_owned())),
    }
}

fn parse_stored<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    serde_json::from_value::<T>(args.clone())
        .map_err(|error| ToolError::InvalidArguments(error.to_string()))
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
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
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
    fn an_empty_success_body_is_null() {
        assert_eq!(
            interpret_response(StatusCode::NO_CONTENT, b"", false),
            Ok(Value::Null)
        );
    }

    #[test]
    fn validate_arguments_rejects_bad_add_movie_input_and_unknown_tools() {
        let empty_profiles = serde_json::json!({
            "tmdbId": 603,
            "rootFolderId": 1,
            "qualityProfileIds": [],
        });
        assert!(matches!(
            validate_arguments("add_movie", &empty_profiles),
            Err(ToolError::InvalidArguments(message))
                if message.contains("qualityProfileIds")
        ));
        let bad_availability = serde_json::json!({
            "tmdbId": 603,
            "rootFolderId": 1,
            "qualityProfileIds": [2],
            "minimumAvailability": "never",
        });
        assert!(matches!(
            validate_arguments("add_movie", &bad_availability),
            Err(ToolError::InvalidArguments(_))
        ));
        assert!(
            validate_arguments(
                "add_movie",
                &serde_json::json!({
                    "tmdbId": 603,
                    "rootFolderId": 1,
                    "qualityProfileIds": [2],
                    "minimumAvailability": "inCinemas",
                })
            )
            .is_ok()
        );
        assert_eq!(
            validate_arguments("no_such_tool", &serde_json::json!({})),
            Err(ToolError::UnknownTool("no_such_tool".to_owned()))
        );
        assert!(validate_arguments("remove_queue_item", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(validate_arguments("delete_movie", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(validate_arguments("delete_show", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(
            validate_arguments(
                "delete_file",
                &serde_json::json!({ "movieId": 1, "fileId": 2 })
            )
            .is_ok()
        );
        assert!(
            validate_arguments(
                "delete_movie",
                &serde_json::json!({ "id": 1, "confirm": true })
            )
            .is_err()
        );
        assert!(
            validate_arguments(
                "request_media",
                &serde_json::json!({
                    "targetKind": "movie",
                    "rootFolderId": 1
                })
            )
            .is_err()
        );
        assert!(
            validate_arguments(
                "request_media",
                &serde_json::json!({
                    "targetKind": "movie",
                    "tmdbId": 603,
                    "rootFolderId": 1
                })
            )
            .is_ok()
        );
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
