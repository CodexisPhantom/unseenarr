//! Integration tests for the import settings endpoint.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use db::settings::Overrides;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const PATH: &str = "/api/v1/settings/import";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(&self.owner), body).await;
        (status, body)
    }
}

async fn app_with_hardlinks_overridden() -> App {
    let mut app = App::new().await;
    app.state.settings_overrides = Overrides::from_vars([(
        "UNSEENARR_SETTING_IMPORT_USE_HARDLINKS".to_owned(),
        "false".to_owned(),
    )]);
    app.router = router(app.state.clone());
    app
}

#[tokio::test]
async fn an_overridden_field_is_reported_on_read() {
    let app = app_with_hardlinks_overridden().await;

    let (status, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["useHardlinks"], false);
    assert_eq!(reply["overridden"], json!(["useHardlinks"]));
}

#[tokio::test]
async fn an_overridden_field_is_refused_naming_the_environment_variable() {
    let app = app_with_hardlinks_overridden().await;

    let (status, reply) = app
        .owner(Method::PUT, PATH, Some(json!({ "useHardlinks": true })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_IMPORT_USE_HARDLINKS"),
        "{reply}"
    );
}

#[tokio::test]
async fn another_field_saves_while_use_hardlinks_is_overridden() {
    let app = app_with_hardlinks_overridden().await;

    let (status, reply) = app
        .owner(
            Method::PUT,
            PATH,
            Some(json!({ "extraFileExtensions": "srt,ass" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["extraFileExtensions"], "srt,ass");
}
