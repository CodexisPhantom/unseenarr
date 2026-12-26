use std::time::{Duration, Instant};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const PATH: &str = "/api/v1/ai/providers";
const KEY: &str = "sup3r-s3cret-provider-key";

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

    /// A user who holds a new role with `permissions`. Returns the user's
    /// cookie and the role id.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let (status, cookie, reply) = self
            .send(Method::POST, "/api/auth/sign-up/email", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let user_id = reply["user"]["id"].as_str().unwrap().to_owned();
        let role = roles::ActiveModel {
            name: Set(format!("Role of {email}")),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for permission in permissions {
            role_permissions::ActiveModel {
                role_id: Set(role.id),
                permission: Set((*permission).into()),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        user_roles::ActiveModel {
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        (user_id, cookie.unwrap(), role.id)
    }
}

fn body(name: &str) -> Value {
    json!({
        "name": name,
        "url": "https://api.openai.example/v1",
        "apiKey": KEY,
        "model": "gpt-test",
    })
}

async fn create(app: &App, name: &str) -> i64 {
    let (status, reply) = app.owner(Method::POST, PATH, Some(body(name))).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

async fn stored_key(app: &App, id: i64) -> Option<String> {
    db::ai_providers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .api_key
}

#[tokio::test]
async fn create_get_list_update_and_delete() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Beta",
                "kind": "ollama",
                "url": "http://ollama:11434",
                "model": "llama3.2",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["kind"], "ollama");
    assert_eq!(reply["enabled"], true);
    assert_eq!(reply["hasApiKey"], false);
    assert_eq!(reply["apiKeyMustBeReentered"], false);

    let (status, one) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["name"], "Alpha");
    assert_eq!(one["kind"], "openai_compatible");
    assert_eq!(one["model"], "gpt-test");
    assert_eq!(one["hasApiKey"], true);

    let (_, list) = app.owner(Method::GET, PATH, None).await;
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| provider["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alpha", "Beta"]);

    let path = format!("{PATH}/{id}");
    let before = stored_key(&app, id).await.unwrap();
    // A rename keeps the stored key.
    let (status, patched) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": "Renamed" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(stored_key(&app, id).await.unwrap(), before);
    assert_eq!(patched["hasApiKey"], true);

    let (status, patched) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "model": "gpt-changed", "enabled": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["model"], "gpt-changed");
    assert_eq!(patched["enabled"], false);

    // An empty key clears it.
    let (status, patched) = app
        .owner(Method::PATCH, &path, Some(json!({ "apiKey": "" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["hasApiKey"], false);
    assert_eq!(stored_key(&app, id).await, None);

    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_key_is_never_returned_or_logged_and_changes_are_audited() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");
    let stored = stored_key(&app, id).await.unwrap();
    assert!(!stored.contains(KEY), "stored encrypted");
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &stored)
            .unwrap()
            .expose(),
        KEY
    );

    let (_, listed) = app.owner(Method::GET, PATH, None).await;
    let (_, one) = app.owner(Method::GET, &path, None).await;
    let (status, changed) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "apiKey": "brand-new-provider-key" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let (status, deleted) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{deleted}");

    let (status, audit) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let actions: Vec<&str> = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["action"].as_str())
        .collect();
    for action in [
        "ai.provider_created",
        "ai.provider_updated",
        "ai.provider_deleted",
    ] {
        assert!(actions.contains(&action), "{actions:?}");
    }
    let updated = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["action"] == "ai.provider_updated")
        .unwrap();
    assert_eq!(updated["data"]["apiKey"], "changed");
    let text = format!("{listed} {one} {changed} {audit}");
    assert!(
        !text.contains(KEY) && !text.contains("brand-new-provider-key"),
        "{text}"
    );
}

#[tokio::test]
async fn rejects_bad_input_and_duplicate_names() {
    let app = App::new().await;
    create(&app, "Alpha").await;
    let (status, reply) = app.owner(Method::POST, PATH, Some(body("Alpha"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "name_taken");

    for (field, bad) in [
        ("name", json!({ "name": " " })),
        ("kind", json!({ "kind": "anthropic" })),
        ("url", json!({ "url": "ftp://x.test/" })),
        ("url", json!({ "url": "http://169.254.169.254/" })),
        ("url", json!({ "url": "not a url" })),
        ("url", json!({ "url": "https://api.openai.example/v1?x=1" })),
        (
            "url",
            json!({ "url": "https://api.openai.example/v1#frag" }),
        ),
        ("model", json!({ "model": " " })),
    ] {
        let mut request = body("New");
        request
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let (status, reply) = app.owner(Method::POST, PATH, Some(request)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }

    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/999"),
            Some(json!({ "name": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let id = create(&app, "Beta").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "name": "Alpha" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "name_taken");
}

#[tokio::test]
async fn patch_rejects_a_blocked_or_invalid_url() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");
    for url in [
        "http://169.254.169.254/",
        "not a url",
        "https://api.openai.example/v1?x=1",
        "https://api.openai.example/v1#frag",
    ] {
        let (status, reply) = app
            .owner(Method::PATCH, &path, Some(json!({ "url": url })))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{url}: {reply}");
        assert_eq!(reply["errors"][0]["field"], "url");
    }
    let (_, one) = app.owner(Method::GET, &path, None).await;
    assert_eq!(one["url"], "https://api.openai.example/v1");
}

#[tokio::test]
async fn providers_need_ai_manage() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");
    let (_, chat_only, _) = app.member("chat@example.com", &["ai:chat"]).await;
    let (_, manager, _) = app.member("manager@example.com", &["ai:manage"]).await;

    for (method, path, payload) in [
        (Method::GET, PATH.to_owned(), None),
        (Method::POST, PATH.to_owned(), Some(body("New"))),
        (Method::GET, path.clone(), None),
        (Method::PATCH, path.clone(), Some(json!({ "name": "x" }))),
        (Method::DELETE, path.clone(), None),
        (Method::POST, format!("{path}/test"), None),
    ] {
        let (status, _, reply) = app
            .send(method.clone(), &path, Some(&chat_only), payload.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(reply["requiredPermission"], "ai:manage");

        let (status, _, reply) = app.send(method, &path, Some(&manager), payload).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{path}: {reply}");
    }
}

#[tokio::test]
async fn test_endpoint_checks_an_openai_compatible_provider_against_a_mock() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": "gpt-test" }, { "id": "other" }]
        })))
        .mount(&server)
        .await;

    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Mock",
                "url": format!("{}/v1", server.uri()),
                "apiKey": "test-key",
                "model": "gpt-test",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ok"], true);
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("gpt-test"), "{message}");
    assert!(message.contains('2'), "{message}");
    assert!(!reply.to_string().contains("test-key"), "{reply}");

    let (status, missing) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Missing model",
                "url": format!("{}/v1", server.uri()),
                "apiKey": "test-key",
                "model": "not-listed",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{missing}");
    let id = missing["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "ai_provider_model_missing");
}

#[tokio::test]
async fn test_endpoint_reports_a_refused_key_and_an_unreachable_provider() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Refused",
                "url": format!("{}/v1", server.uri()),
                "apiKey": "wrong-key",
                "model": "gpt-test",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "ai_provider_unauthorized");
    assert!(!reply.to_string().contains("wrong-key"), "{reply}");

    // A port that was just free has nothing listening on it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Gone",
                "url": format!("http://127.0.0.1:{port}/v1"),
                "model": "gpt-test",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    drop(server);
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "ai_provider_unavailable");

    let (status, _) = app
        .owner(Method::POST, &format!("{PATH}/999/test"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_endpoint_checks_an_ollama_provider_and_an_unreadable_key() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .and(header("authorization", "Bearer ollama-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{ "name": "llama3.2:latest" }]
        })))
        .mount(&server)
        .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Local",
                "kind": "ollama",
                "url": server.uri(),
                "apiKey": "ollama-key",
                "model": "llama3.2",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ok"], true);
    assert!(
        reply["message"].as_str().unwrap().contains("llama3.2"),
        "{reply}"
    );

    // A key encrypted with another root secret cannot be read.
    let foreign = db::secret::SecretKey::derive("another root secret");
    let wrong = db::secret::encrypt(&foreign, &db::secret::Secret::new("x"));
    let mut active: db::entities::ai_providers::ActiveModel =
        db::entities::ai_providers::Entity::find_by_id(id as i32)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    active.api_key = Set(Some(wrong));
    active.update(&app.state.db).await.unwrap();

    let (status, one) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["hasApiKey"], false);
    assert_eq!(one["apiKeyMustBeReentered"], true);

    let (status, listed) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed = listed.as_array().unwrap();
    let provider = listed
        .iter()
        .find(|provider| provider["id"].as_i64() == Some(id))
        .unwrap();
    assert_eq!(provider["hasApiKey"], false);
    assert_eq!(provider["apiKeyMustBeReentered"], true);

    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "ai_provider_api_key_unreadable");
    assert!(!reply.to_string().contains("ollama-key"), "{reply}");
}

#[tokio::test]
async fn owner_and_catalog_hold_the_ai_permissions() {
    let app = App::new().await;
    let (status, me) = app.owner(Method::GET, "/api/v1/me", None).await;
    assert_eq!(status, StatusCode::OK);
    let permissions: Vec<&str> = me["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|permission| permission.as_str().unwrap())
        .collect();
    assert!(permissions.contains(&"ai:chat"), "{permissions:?}");
    assert!(permissions.contains(&"ai:manage"), "{permissions:?}");

    let (status, catalog) = app.owner(Method::GET, "/api/v1/permissions", None).await;
    assert_eq!(status, StatusCode::OK);
    let catalog: Vec<&str> = catalog
        .as_array()
        .unwrap()
        .iter()
        .map(|permission| permission.as_str().unwrap())
        .collect();
    assert_eq!(catalog.last(), Some(&"ai:manage"));
}

#[tokio::test]
async fn test_endpoint_honours_the_provider_timeout() {
    let app = App::new().await;
    let (status, updated) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/ai",
            Some(json!({ "providerTimeoutSeconds": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(1800))
                .set_body_json(json!({ "data": [{ "id": "gpt-test" }] })),
        )
        .mount(&server)
        .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Slow",
                "url": format!("{}/v1", server.uri()),
                "apiKey": "test-key",
                "model": "gpt-test",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let started = Instant::now();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "ai_provider_unavailable");
    assert_eq!(reply["detail"], "the provider did not answer in time");
    assert!(
        started.elapsed() < Duration::from_millis(1600),
        "the test endpoint waited {:?}",
        started.elapsed()
    );
}
