//! Runs catalog tools through the `/api/v1` router in process (ADR 0015).

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tools::{
    GetHealthInput, GetMovieInput, ListMoviesInput, ToolDef, ToolError, ToolExecutor, catalog,
};
use tower::ServiceExt;

use crate::AppState;
use crate::access::Caller;

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// The `/api/v1` route that backs `tool`, with `{id}` where the executor
/// fills in an argument.
#[must_use]
pub fn backing_route(tool: &str) -> Option<(Method, &'static str)> {
    match tool {
        "list_movies" => Some((Method::GET, "/api/v1/movies")),
        "get_movie" => Some((Method::GET, "/api/v1/movies/{id}")),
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
