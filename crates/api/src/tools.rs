//! Runs catalog tools through the `/api/v1` router in process (ADR 0015).

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tools::{
    GetHealthInput, GetMovieInput, ListMoviesInput, ToolDef, ToolError, ToolExecutor, catalog,
};
use tower::ServiceExt;

use crate::AppState;
use crate::access::Caller;

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Runs tools on the API router with the caller attached.
#[derive(Clone)]
pub struct ApiToolExecutor {
    router: Router,
}

impl ApiToolExecutor {
    #[must_use]
    pub fn new(state: AppState) -> Self {
        let router = crate::routes()
            .into_router(&state)
            .with_state(state.clone());
        Self { router }
    }

    async fn get(&self, path: &str, caller: &Caller) -> Result<Value, ToolError> {
        let mut request = Request::builder()
            .method(Method::GET)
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
        let bytes = to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .map_err(|error| ToolError::Failed(error.to_string()));
        }
        match status {
            StatusCode::FORBIDDEN => Err(ToolError::Forbidden),
            StatusCode::NOT_FOUND => Err(ToolError::NotFound),
            other => Err(ToolError::Failed(format!(
                "{} {}: {}",
                other.as_u16(),
                other.canonical_reason().unwrap_or("request failed"),
                String::from_utf8_lossy(&bytes)
            ))),
        }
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
        match name {
            "list_movies" => {
                let _: ListMoviesInput = parse_args(args)?;
                self.get("/api/v1/movies", caller).await
            }
            "get_movie" => {
                let input: GetMovieInput = parse_args(args)?;
                self.get(&format!("/api/v1/movies/{}", input.id), caller)
                    .await
            }
            "get_health" => {
                let _: GetHealthInput = parse_args(args)?;
                self.get("/api/v1/health", caller).await
            }
            _ => Err(ToolError::UnknownTool(name.to_owned())),
        }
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
