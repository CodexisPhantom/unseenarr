//! RFC 9457 problem details (docs/05-api.md).

use axum::Json;
use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    /// URI that identifies the problem kind.
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    /// Stable machine-readable string. Clients switch on this.
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_permission: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

impl Problem {
    pub fn new(status: StatusCode, code: &str, title: &str) -> Self {
        Self {
            kind: format!("https://unseenarr.invalid/problems/{code}"),
            title: title.into(),
            status: status.as_u16(),
            code: code.into(),
            detail: None,
            required_permission: None,
            errors: Vec::new(),
        }
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Not found")
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        )
    }

    pub fn forbidden(permission: unseenarr_core::permission::Permission) -> Self {
        let mut problem = Self::new(StatusCode::FORBIDDEN, "forbidden", "Permission denied");
        problem.detail = Some(format!("missing permission `{permission}`"));
        problem.required_permission = Some(permission.as_str().to_owned());
        problem
    }

    pub fn validation(field: &str, message: &str) -> Self {
        let mut problem = Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Validation failed",
        );
        problem.detail = Some(format!("{field} {message}"));
        problem.errors.push(FieldError {
            field: field.into(),
            message: message.into(),
        });
        problem
    }

    pub fn conflict(code: &str, title: &str) -> Self {
        Self::new(StatusCode::CONFLICT, code, title)
    }

    /// Authenticated, but this particular action is refused whatever the
    /// permissions are.
    pub fn refused(code: &str, title: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, title)
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Internal server error",
        )
    }

    /// A change refused because the environment overrides the setting.
    pub fn setting_overridden(key: &str) -> Self {
        let mut problem = Self::conflict("setting_overridden", "The environment sets this setting");
        problem.detail = Some(format!(
            "Change {} in the environment instead.",
            db::settings::Overrides::var_name(key)
        ));
        problem
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let headers = [(header::CONTENT_TYPE, "application/problem+json")];
        (status, headers, Json(self)).into_response()
    }
}

/// The largest rejection body worth buffering to check its text. Axum writes
/// short plain text bodies for extractor rejections.
const MAX_REJECTION_BODY: usize = 8192;

/// The problem equivalent of an Axum extractor rejection, if `body` is one.
/// Axum has no router-level rejection handler. Its default rejection
/// responses are plain text with no `code`, so the frontend cannot switch on
/// them. The `(Error)` rejection variants append the inner error to a fixed
/// prefix, so matching is by status and prefix.
fn rejection_problem(status: StatusCode, body: &str) -> Option<Problem> {
    let body = body.trim();
    let (code, title) = match status {
        StatusCode::BAD_REQUEST
            if body.starts_with("Failed to parse the request body as JSON")
                || body.starts_with("Failed to deserialize query string")
                || body.starts_with("Failed to deserialize form")
                || body.starts_with("Failed to buffer the request body")
                || body.starts_with("Request body didn't contain valid UTF-8")
                || body.starts_with("Invalid UTF-8 in `")
                || body.starts_with("Invalid URL:") =>
        {
            ("bad_request", "Bad request")
        }
        StatusCode::PAYLOAD_TOO_LARGE if body.starts_with("Failed to buffer the request body") => {
            ("payload_too_large", "Payload too large")
        }
        StatusCode::UNSUPPORTED_MEDIA_TYPE
            if body == "Expected request with `Content-Type: application/json`"
                || body.starts_with("Form requests must have") =>
        {
            ("unsupported_media_type", "Unsupported media type")
        }
        StatusCode::UNPROCESSABLE_ENTITY
            if body.starts_with("Failed to deserialize the JSON body into the target type")
                || body.starts_with("Failed to deserialize form body") =>
        {
            ("validation", "Validation failed")
        }
        StatusCode::INTERNAL_SERVER_ERROR
            if body.starts_with("Missing request extension")
                || body.starts_with("No paths parameters found for matched route")
                || body.starts_with("No matched path found")
                || body.starts_with("The matched route is not nested")
                || body.starts_with("Wrong number of path arguments")
                || body.starts_with("Unsupported type `") =>
        {
            return Some(Problem::internal());
        }
        _ => return None,
    };
    let mut problem = Problem::new(status, code, title);
    problem.detail = Some(body.to_owned());
    Some(problem)
}

/// Middleware for the `/api/v1` router: answers extractor rejections (a
/// malformed JSON body, a body that does not match the schema, a missing
/// content type, an unparsable query or path parameter) as problem details
/// instead of Axum plain text. Only small plain text error bodies are
/// buffered and checked, so streaming responses pass through untouched.
pub(crate) async fn rejection_to_problem(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    if !matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::INTERNAL_SERVER_ERROR
    ) {
        return response;
    }
    let plain_text = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/plain"));
    // Rejection bodies are in-memory text, so their size hint is exact.
    // A content-length header, when a handler set one, counts too. Bodies
    // of unknown size pass through untouched rather than being drained.
    let length_fits = response
        .body()
        .size_hint()
        .exact()
        .and_then(|len| usize::try_from(len).ok())
        .or_else(|| {
            response
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok())
        })
        .is_some_and(|len| len <= MAX_REJECTION_BODY);
    if !plain_text || !length_fits {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REJECTION_BODY).await else {
        return Problem::internal().into_response();
    };
    let text = String::from_utf8_lossy(&bytes);
    match rejection_problem(status, &text) {
        Some(problem) => problem.into_response(),
        None => Response::from_parts(parts, Body::from(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_json_body_maps_to_bad_request() {
        let problem = rejection_problem(
            StatusCode::BAD_REQUEST,
            "Failed to parse the request body as JSON: expected value at line 1 column 1",
        )
        .unwrap();
        assert_eq!(problem.status, 400);
        assert_eq!(problem.code, "bad_request");
        assert_eq!(
            problem.detail.as_deref(),
            Some("Failed to parse the request body as JSON: expected value at line 1 column 1")
        );
    }

    #[test]
    fn json_body_with_missing_fields_maps_to_validation() {
        let problem = rejection_problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Failed to deserialize the JSON body into the target type: missing field `name` at line 1 column 2",
        )
        .unwrap();
        assert_eq!(problem.status, 422);
        assert_eq!(problem.code, "validation");
    }

    #[test]
    fn missing_json_content_type_maps_to_unsupported_media_type() {
        let problem = rejection_problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected request with `Content-Type: application/json`",
        )
        .unwrap();
        assert_eq!(problem.status, 415);
        assert_eq!(problem.code, "unsupported_media_type");
    }

    #[test]
    fn bad_query_and_path_params_map_to_bad_request() {
        for body in [
            "Failed to deserialize query string: invalid digit found in string",
            "Invalid URL: invalid digit found in string",
            "Invalid UTF-8 in `id`",
        ] {
            let problem = rejection_problem(StatusCode::BAD_REQUEST, body).unwrap();
            assert_eq!(problem.code, "bad_request", "{body}");
        }
    }

    #[test]
    fn oversized_body_maps_to_payload_too_large() {
        let problem = rejection_problem(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Failed to buffer the request body: request body limit exceeded",
        )
        .unwrap();
        assert_eq!(problem.status, 413);
        assert_eq!(problem.code, "payload_too_large");
    }

    #[test]
    fn internal_rejections_map_to_internal_without_detail() {
        for body in [
            "Missing request extension: no extension found",
            "Wrong number of path arguments for `Path`. Expected 1 but got 0",
        ] {
            let problem = rejection_problem(StatusCode::INTERNAL_SERVER_ERROR, body).unwrap();
            assert_eq!(problem.code, "internal", "{body}");
            assert!(problem.detail.is_none(), "{body}");
        }
    }

    #[test]
    fn other_plain_text_errors_are_left_alone() {
        assert!(rejection_problem(StatusCode::BAD_REQUEST, "name is taken").is_none());
        assert!(
            rejection_problem(
                StatusCode::OK,
                "Failed to parse the request body as JSON: expected value"
            )
            .is_none()
        );
        assert!(
            rejection_problem(
                StatusCode::NOT_FOUND,
                "Failed to parse the request body as JSON"
            )
            .is_none()
        );
    }
}
