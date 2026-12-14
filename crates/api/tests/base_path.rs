use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";

struct App {
    router: Router,
    _dir: TempDir,
}

impl App {
    async fn new(base_url: Option<&str>, seed: bool) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        if seed {
            db::testing::insert_user(&db, "u1").await;
        }
        let state = AppState::new(db, "test secret", base_url).await.unwrap();
        Self {
            router: router(state),
            _dir: dir,
        }
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let request = Request::get(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }
}

#[tokio::test]
async fn api_routes_are_served_only_under_the_base_path() {
    let app = App::new(Some("http://unseenarr.test/unseenarr"), true).await;
    let (status, body) = app.get("/unseenarr/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));

    // Health is the one exception: it also answers at the root, so the Docker
    // HEALTHCHECK probing the container port stays green under a sub-path
    // (#377). Every other route stays under the prefix only.
    let (status, body) = app.get("/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));

    let (status, _) = app.get("/api/auth/ok").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app.get("/unseenarrfoo/api/v1/health").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn degenerate_base_path_prefixing_health_still_serves_under_the_prefix() {
    // "/api" prefixes "/api/v1/health": the root alias must not conflict with
    // the nest (router construction would panic on a route conflict).
    let app = App::new(Some("http://unseenarr.test/api"), true).await;
    let (status, body) = app.get("/api/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn health_at_the_root_answers_before_setup_under_a_base_path() {
    // The HEALTHCHECK runs from container start, before any Owner exists.
    let app = App::new(Some("http://unseenarr.test/unseenarr"), false).await;
    let (status, body) = app.get("/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["database"], "ok");
}

#[tokio::test]
async fn auth_routes_are_served_under_the_base_path() {
    let app = App::new(Some("http://unseenarr.test/unseenarr"), true).await;
    let (status, body) = app.get("/unseenarr/api/auth/ok").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    let (status, _) = app.get("/api/auth/ok").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn setup_works_under_the_base_path() {
    let app = App::new(Some("http://unseenarr.test/unseenarr"), false).await;
    let body = json!({"name":"Owner","email":"owner@example.com","password":"correct horse"});
    let request = Request::post("/unseenarr/api/v1/setup")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "http://unseenarr.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let cookies: Vec<String> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    let cookie = cookies
        .iter()
        .find(|c| c.contains("session_token="))
        .expect("a session cookie");
    assert!(cookie.contains("Path=/"));
}

#[tokio::test]
async fn app_state_rejects_an_invalid_base_url() {
    let (db, _dir) = db::testing::temp_db().await;
    for invalid in [
        "",
        "/unseenarr",
        "not a url",
        "ftp://unseenarr.test/unseenarr",
    ] {
        match AppState::new(db.clone(), "test secret", Some(invalid)).await {
            Ok(_) => panic!("accepted invalid base URL {invalid:?}"),
            Err(error) => {
                let message = error.to_string();
                assert!(
                    message.contains("UNSEENARR_BASE_URL"),
                    "error for {invalid:?} does not name the variable: {message}"
                );
            }
        }
    }
}

#[tokio::test]
async fn root_base_keeps_the_existing_paths() {
    let (db, _dir) = db::testing::temp_db().await;
    db::testing::insert_user(&db, "u1").await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    assert!(state.base_path.is_empty());
    let router = router(state);
    let response = router
        .oneshot(
            Request::get("/api/v1/health")
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}
