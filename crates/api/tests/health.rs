use api::{AppState, router};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

async fn get(path: &str) -> (StatusCode, String, Value) {
    let (db, _dir) = db::testing::temp_db().await;
    // Past the first-run setup, which answers 503 on other routes.
    db::testing::insert_user(&db, "u1").await;
    let request = Request::get(path).body(Body::empty()).unwrap();
    let state = AppState::new(db, "test secret", None).await.unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .to_owned();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, content_type, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn health_returns_version_and_database_status() {
    let (status, content_type, body) = get("/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/json");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["database"], "ok");
    assert_eq!(body["status"], "ok");
    assert!(body["startedAt"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(body["uptimeSeconds"].as_u64().is_some());
    assert!(body["databaseLatencyMs"].as_u64().is_some());
    // No scheduler runs tasks in this test and no task has registered.
    assert_eq!(body["tasks"]["registered"], 0);
    assert_eq!(body["tasks"]["running"], 0);
    assert_eq!(body["tasks"]["failed"], 0);
    assert_eq!(body["scheduler"], "unavailable");
}

#[tokio::test]
async fn health_reports_503_when_the_database_is_unavailable() {
    let (db, _dir) = db::testing::temp_db().await;
    db::testing::insert_user(&db, "u1").await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    state.db.clone().close().await.unwrap();
    let request = Request::get("/api/v1/health").body(Body::empty()).unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["status"], "error");
    assert_eq!(body["database"], "error");
    assert!(body["databaseLatencyMs"].is_null());
    // The task counts cannot be read from the closed database either.
    assert!(body["tasks"].is_null());
}

#[tokio::test]
async fn unknown_route_returns_problem_details() {
    let (status, content_type, body) = get("/api/v1/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(body["code"], "not_found");
    assert_eq!(body["status"], 404);
    assert_eq!(body["type"], "https://unseenarr.invalid/problems/not_found");
}

#[tokio::test]
async fn compat_prefixes_do_not_fall_back_to_the_app() {
    // The compat API answers for its own prefix: an unauthenticated request is
    // refused with a Radarr-style 401 instead of the app shell or problem JSON.
    let (status, content_type, body) = get("/radarr/api/v3/nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(content_type, "application/json");
    assert_eq!(body["error"], "Unauthorized");
}

#[test]
fn openapi_document_describes_health() {
    let document = serde_json::to_value(api::openapi()).unwrap();
    let ok = &document["paths"]["/api/v1/health"]["get"]["responses"]["200"];
    assert_eq!(
        ok["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Health"
    );
    assert!(document["components"]["schemas"]["Problem"].is_object());
}
