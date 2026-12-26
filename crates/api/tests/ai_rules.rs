//! Integration tests for event-triggered AI rules (issue #526).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use chrono::Utc;
use db::entities::{movies, role_permissions, roles, root_folders, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const RULES: &str = "/api/v1/ai/rules";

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

    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": email, "email": email, "password": PASSWORD });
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

    async fn add_provider(&self, url: &str) -> i64 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/ai/providers",
                Some(json!({
                    "name": "Fake provider",
                    "kind": "openai_compatible",
                    "url": url,
                    "apiKey": "fake-key",
                    "model": "gpt-test",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap()
    }

    async fn add_api_key(&self, permissions: &[&str]) -> (String, i32) {
        let (status, _, created) = self
            .send(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(&self.owner),
                Some(json!({ "name": "Rule key", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let key = created["key"].as_str().unwrap().to_owned();
        let id = created["apiKey"]["id"].as_i64().unwrap() as i32;
        (key, id)
    }

    async fn send_with_key(
        &self,
        method: Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header("X-Api-Key", key);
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
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn add_rule(&self, cookie: Option<&str>, body: Value) -> Value {
        let (status, _, reply) = self
            .send(
                Method::POST,
                RULES,
                cookie.or(Some(&self.owner)),
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply
    }

    async fn runs(&self, id: i64) -> Vec<Value> {
        let (status, body) = self
            .owner(Method::GET, &format!("{RULES}/{id}/runs"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body.as_array().unwrap().clone()
    }

    async fn seed_movie(&self) -> i32 {
        let root = root_folders::ActiveModel {
            path: Set("/movies-ai-rules".into()),
            media_kind: Set("movie".into()),
            library_id: Set(1),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let movie = movies::ActiveModel {
            tmdb_id: Set(603),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            genres: Set(json!([])),
            root_folder_id: Set(root.id),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        movie.id
    }
}

struct ProviderServer {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for ProviderServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn text_reply(text: &str) -> Vec<String> {
    vec![
        format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "content": text } }] })
        ),
        "data: [DONE]\n\n".into(),
    ]
}

fn tool_reply(id: &str, name: &str, arguments: &str) -> Vec<String> {
    vec![
        format!(
            "data: {}\n\n",
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": arguments }
                        }]
                    }
                }]
            })
        ),
        "data: [DONE]\n\n".into(),
    ]
}

async fn provider_server(responses: Vec<Vec<String>>) -> ProviderServer {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let handler_requests = Arc::clone(&requests);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: Bytes| {
            let requests = Arc::clone(&handler_requests);
            let queue = Arc::clone(&queue);
            async move {
                let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                requests.lock().unwrap().push(value);
                let chunks = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| text_reply("Rule reply."));
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(chunks.concat()))
                    .unwrap()
            }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ProviderServer {
        url: format!("http://{addr}/v1"),
        requests,
        handle,
    }
}

fn now_plus(seconds: i64) -> chrono::DateTime<Utc> {
    Utc::now() + chrono::Duration::seconds(seconds)
}

#[tokio::test]
async fn redelivered_event_fires_a_rule_once() {
    let app = App::new().await;
    let provider = provider_server(vec![text_reply("Rule reply.")]).await;
    app.add_provider(&provider.url).await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Import watcher",
                "eventKind": "import.completed",
                "filters": { "movieId": 7 },
                "promptTemplate": "Movie {{title}} imported",
                "tools": [],
                "maxRunsPerHour": 10,
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    for _ in 0..2 {
        api::events::emit(
            &app.state,
            "import.completed",
            json!({ "movieId": 7, "title": "Dune", "downloadId": 11 }),
            "system",
            Some("download:11"),
        )
        .await;
    }
    assert_eq!(db::events::list(&app.state.db).await.unwrap().len(), 1);

    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.ran, 1);
    assert_eq!(summary.succeeded, 1);

    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "redelivered event fired twice");
    let body = serde_json::to_string(&requests[0]).unwrap();
    assert!(body.contains("Movie Dune imported"), "{body}");
    drop(requests);

    let runs = app.runs(rule_id).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["status"], "ok");
    assert_eq!(runs[0]["output"], "Rule reply.");
    assert_eq!(runs[0]["dedupeKey"], "download:11");

    // Another pass finds nothing pending and makes no call.
    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(2))
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(app.runs(rule_id).await.len(), 1);
}

#[tokio::test]
async fn agent_caused_events_never_trigger_rules() {
    let app = App::new().await;
    let provider = provider_server(vec![]).await;
    app.add_provider(&provider.url).await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Grab watcher",
                "eventKind": "release.grabbed",
                "filters": {},
                "promptTemplate": "Event {{kind}}",
                "tools": [],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    api::events::emit(
        &app.state,
        "release.grabbed",
        json!({ "movieId": 1, "releaseTitle": "Dune.2024" }),
        "agent:assistant",
        Some("download:1"),
    )
    .await;
    api::events::emit(
        &app.state,
        "release.grabbed",
        json!({ "movieId": 1, "releaseTitle": "Dune.2024" }),
        "agent:rule:4",
        Some("download:2"),
    )
    .await;
    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(app.runs(rule_id).await.is_empty());
}

#[tokio::test]
async fn debounce_coalesces_a_burst_and_filters_select_events() {
    let app = App::new().await;
    let provider = provider_server(vec![text_reply("Debounced.")]).await;
    app.add_provider(&provider.url).await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Burst watcher",
                "eventKind": "search.empty",
                "filters": { "movieId": { "in": [1, 2] } },
                "promptTemplate": "Empty search for {{title}}",
                "tools": [],
                "debounceSeconds": 60,
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    // A non-matching event is ignored entirely.
    api::events::emit(
        &app.state,
        "search.empty",
        json!({ "movieId": 99, "title": "Other" }),
        "system",
        Some("other"),
    )
    .await;
    assert!(app.runs(rule_id).await.is_empty());

    for (index, title) in ["First", "Second", "Third"].into_iter().enumerate() {
        api::events::emit(
            &app.state,
            "search.empty",
            json!({ "movieId": 1, "title": title }),
            "system",
            Some(&format!("search:{index}")),
        )
        .await;
    }
    let pending = app.runs(rule_id).await;
    assert_eq!(pending.len(), 3);
    assert!(pending.iter().all(|run| run["status"] == "pending"));

    // Before the trailing debounce window ends, nothing runs.
    let summary = api::ai_rules::process_pending_at(&app.state, Utc::now())
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert!(provider.requests.lock().unwrap().is_empty());

    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(61))
        .await
        .unwrap();
    assert_eq!(summary.ran, 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let body = serde_json::to_string(&provider.requests.lock().unwrap()[0]).unwrap();
    assert!(body.contains("Empty search for Third"), "{body}");

    let runs = app.runs(rule_id).await;
    assert_eq!(runs.len(), 3);
    let skipped = runs.iter().filter(|run| run["status"] == "skipped").count();
    assert_eq!(skipped, 2, "{runs:?}");
    for run in runs.iter().filter(|run| run["status"] == "skipped") {
        assert_eq!(run["reason"], "debounced");
    }
    assert_eq!(
        runs.iter().filter(|run| run["status"] == "ok").count(),
        1,
        "{runs:?}"
    );
}

#[tokio::test]
async fn cooldown_and_hourly_cap_hold() {
    let app = App::new().await;
    let provider = provider_server(vec![]).await;
    app.add_provider(&provider.url).await;

    let cooling = app
        .add_rule(
            None,
            json!({
                "name": "Cooling rule",
                "eventKind": "download.completed",
                "promptTemplate": "Done {{title}}",
                "cooldownSeconds": 3600,
                "maxRunsPerHour": 100,
            }),
        )
        .await;
    let cooling_id = cooling["id"].as_i64().unwrap();
    for index in 0..4 {
        api::events::emit(
            &app.state,
            "download.completed",
            json!({ "movieId": 1, "title": "Dune" }),
            "system",
            Some(&format!("cool:{index}")),
        )
        .await;
    }
    let base = now_plus(1);
    let summary = api::ai_rules::process_pending_at(&app.state, base)
        .await
        .unwrap();
    assert_eq!(summary.ran, 1);
    assert_eq!(summary.skipped, 3);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let runs = app.runs(cooling_id).await;
    assert_eq!(runs.iter().filter(|run| run["status"] == "ok").count(), 1);
    assert_eq!(
        runs.iter()
            .filter(|run| run["status"] == "skipped" && run["reason"] == "cooldown")
            .count(),
        3,
        "{runs:?}"
    );

    // After the cooldown the next matching event runs again.
    api::events::emit(
        &app.state,
        "download.completed",
        json!({ "movieId": 1, "title": "Dune" }),
        "system",
        Some("cool:later"),
    )
    .await;
    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(3602))
        .await
        .unwrap();
    assert_eq!(summary.ran, 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);

    let capped = app
        .add_rule(
            None,
            json!({
                "name": "Capped rule",
                "eventKind": "import.failed",
                "promptTemplate": "Failed {{title}}",
                "cooldownSeconds": 0,
                "maxRunsPerHour": 2,
            }),
        )
        .await;
    let capped_id = capped["id"].as_i64().unwrap();
    for index in 0..4 {
        api::events::emit(
            &app.state,
            "import.failed",
            json!({ "movieId": 2, "title": "Arrival" }),
            "system",
            Some(&format!("cap:{index}")),
        )
        .await;
    }
    let before = provider.requests.lock().unwrap().len();
    let cap_time = now_plus(3603);
    let summary = api::ai_rules::process_pending_at(&app.state, cap_time)
        .await
        .unwrap();
    assert_eq!(summary.ran, 2);
    assert_eq!(summary.skipped, 2);
    assert_eq!(provider.requests.lock().unwrap().len() - before, 2);
    let runs = app.runs(capped_id).await;
    assert_eq!(runs.iter().filter(|run| run["status"] == "ok").count(), 2);
    assert_eq!(
        runs.iter()
            .filter(|run| run["status"] == "skipped" && run["reason"] == "hourly_cap")
            .count(),
        2,
        "{runs:?}"
    );
}

#[tokio::test]
async fn a_disabled_creator_stops_pending_rules() {
    let app = App::new().await;
    let provider = provider_server(vec![]).await;
    app.add_provider(&provider.url).await;
    let (user_id, cookie, _) = app
        .member("rule-user@example.com", &["ai:manage", "library:read"])
        .await;
    let rule = app
        .add_rule(
            Some(&cookie),
            json!({
                "name": "Member rule",
                "eventKind": "movie.added",
                "promptTemplate": "Added {{title}}",
                "tools": ["list_movies"],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();
    assert_eq!(rule["createdBy"], user_id);

    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": 1, "title": "Dune" }),
        "system",
        Some("movie:1"),
    )
    .await;
    assert_eq!(app.runs(rule_id).await[0]["status"], "pending");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{user_id}"),
            Some(json!({ "disabled": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert_eq!(summary.skipped, 1);
    assert!(provider.requests.lock().unwrap().is_empty());
    let runs = app.runs(rule_id).await;
    assert_eq!(runs[0]["status"], "skipped");
    assert_eq!(runs[0]["reason"], "creator_disabled");
}

#[tokio::test]
async fn losing_a_tool_permission_stops_pending_rules() {
    let app = App::new().await;
    let provider = provider_server(vec![]).await;
    app.add_provider(&provider.url).await;
    let (_, cookie, role_id) = app
        .member("perm-user@example.com", &["ai:manage", "library:read"])
        .await;
    let rule = app
        .add_rule(
            Some(&cookie),
            json!({
                "name": "Permission rule",
                "eventKind": "movie.added",
                "promptTemplate": "Added {{title}}",
                "tools": ["list_movies"],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": 1, "title": "Dune" }),
        "system",
        Some("movie:2"),
    )
    .await;
    assert_eq!(app.runs(rule_id).await[0]["status"], "pending");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/roles/{role_id}"),
            Some(json!({ "permissions": ["ai:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert_eq!(summary.skipped, 1);
    assert!(provider.requests.lock().unwrap().is_empty());
    let runs = app.runs(rule_id).await;
    assert_eq!(runs[0]["status"], "skipped");
    assert_eq!(runs[0]["reason"], "permission_lost");
}

#[tokio::test]
async fn losing_ai_manage_stops_pending_rules_even_without_tools() {
    let app = App::new().await;
    let provider = provider_server(vec![]).await;
    app.add_provider(&provider.url).await;
    let (_, cookie, role_id) = app
        .member("manage-lost@example.com", &["ai:manage", "library:read"])
        .await;
    let rule = app
        .add_rule(
            Some(&cookie),
            json!({
                "name": "No tools rule",
                "eventKind": "movie.added",
                "promptTemplate": "Added {{title}}",
                "tools": [],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": 3, "title": "Arrival" }),
        "system",
        Some("movie:3"),
    )
    .await;
    assert_eq!(app.runs(rule_id).await[0]["status"], "pending");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/roles/{role_id}"),
            Some(json!({ "permissions": ["library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.ran, 0);
    assert_eq!(summary.skipped, 1);
    assert!(provider.requests.lock().unwrap().is_empty());
    let runs = app.runs(rule_id).await;
    assert_eq!(runs[0]["status"], "skipped");
    assert_eq!(runs[0]["reason"], "permission_lost");
}

#[tokio::test]
async fn another_manager_can_only_disable_or_delete_a_rule() {
    let app = App::new().await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Owner rule",
                "eventKind": "import.failed",
                "filters": { "movieId": 7 },
                "promptTemplate": "Failed {{title}}",
                "tools": ["list_movies"],
                "debounceSeconds": 5,
                "cooldownSeconds": 60,
                "maxRunsPerHour": 10,
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();
    let path = format!("{RULES}/{rule_id}");
    let (_, manager_cookie, _) = app
        .member("other-manager@example.com", &["ai:manage"])
        .await;

    for patch in [
        json!({}),
        json!({ "name": "Takeover" }),
        json!({ "eventKind": "movie.added" }),
        json!({ "filters": {} }),
        json!({ "promptTemplate": "Run something else" }),
        json!({ "providerId": null }),
        json!({ "tools": [] }),
        json!({ "autoApprove": [] }),
        json!({ "debounceSeconds": 1 }),
        json!({ "cooldownSeconds": 1 }),
        json!({ "maxRunsPerHour": 2 }),
        json!({ "enabled": true }),
        json!({ "enabled": false, "promptTemplate": "Sneaky" }),
    ] {
        let (status, _, reply) = app
            .send(
                Method::PATCH,
                &path,
                Some(&manager_cookie),
                Some(patch.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{patch}: {reply}");
        assert_eq!(reply["code"], "rule_creator_only", "{patch}: {reply}");
    }

    // Another manager may disable the rule, but not re-enable or rename it.
    let (status, _, disabled) = app
        .send(
            Method::PATCH,
            &path,
            Some(&manager_cookie),
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["enabled"], false);
    for patch in [json!({ "enabled": true }), json!({ "name": "Renamed" })] {
        let (status, _, reply) = app
            .send(Method::PATCH, &path, Some(&manager_cookie), Some(patch))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
        assert_eq!(reply["code"], "rule_creator_only");
    }

    // The creator can re-enable and change their rule.
    let (status, patched) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "enabled": true, "promptTemplate": "Still mine {{title}}" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["enabled"], true);
    assert_eq!(patched["promptTemplate"], "Still mine {{title}}");

    // Another manager may delete a rule they do not own.
    let second = app
        .add_rule(
            None,
            json!({
                "name": "Delete me",
                "eventKind": "movie.added",
                "promptTemplate": "Added",
            }),
        )
        .await;
    let second_id = second["id"].as_i64().unwrap();
    let (status, _, reply) = app
        .send(
            Method::DELETE,
            &format!("{RULES}/{second_id}"),
            Some(&manager_cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (status, _) = app
        .owner(Method::GET, &format!("{RULES}/{second_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_rule_offers_and_runs_its_configured_tools() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let provider = provider_server(vec![
        tool_reply(
            "call_1",
            "set_monitored",
            &json!({ "target": "movie", "id": movie_id, "monitored": false }).to_string(),
        ),
        text_reply("Updated."),
    ])
    .await;
    app.add_provider(&provider.url).await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Auto monitor",
                "eventKind": "movie.added",
                "promptTemplate": "Update {{title}}",
                "tools": ["set_monitored"],
                "autoApprove": ["set_monitored"],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();

    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": movie_id, "title": "The Matrix" }),
        "system",
        Some("movie:matrix"),
    )
    .await;
    let summary = api::ai_rules::process_pending_at(&app.state, now_plus(1))
        .await
        .unwrap();
    assert_eq!(summary.succeeded, 1);

    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let offered: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(offered, vec!["set_monitored"]);
    drop(requests);

    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.model.monitored, "auto-approved tool did not run");
    let runs = app.runs(rule_id).await;
    assert_eq!(runs[0]["status"], "ok");
    assert_eq!(runs[0]["output"], "Updated.");
}

#[tokio::test]
async fn api_key_callers_cannot_create_or_change_rule_behavior() {
    let app = App::new().await;
    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Owner rule",
                "eventKind": "movie.added",
                "promptTemplate": "Added {{title}}",
                "tools": ["list_movies"],
            }),
        )
        .await;
    let rule_id = rule["id"].as_i64().unwrap();
    let path = format!("{RULES}/{rule_id}");
    let (key, _) = app.add_api_key(&["ai:manage"]).await;

    let (status, reply) = app
        .send_with_key(
            Method::POST,
            RULES,
            &key,
            Some(json!({
                "name": "Key rule",
                "eventKind": "movie.added",
                "promptTemplate": "Added",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "session_required");

    for patch in [
        json!({ "name": "Renamed" }),
        json!({ "eventKind": "import.failed" }),
        json!({ "filters": {} }),
        json!({ "promptTemplate": "Changed" }),
        json!({ "providerId": null }),
        json!({ "tools": ["list_movies", "set_monitored"] }),
        json!({ "autoApprove": [] }),
        json!({ "debounceSeconds": 1 }),
        json!({ "cooldownSeconds": 1 }),
        json!({ "maxRunsPerHour": 2 }),
        json!({ "enabled": true }),
    ] {
        let (status, reply) = app
            .send_with_key(Method::PATCH, &path, &key, Some(patch.clone()))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{patch}: {reply}");
        assert_eq!(reply["code"], "session_required", "{patch}: {reply}");
    }

    // Disabling and deleting stay available to an API key with ai:manage.
    let (status, disabled) = app
        .send_with_key(
            Method::PATCH,
            &path,
            &key,
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["enabled"], false);

    let (status, reply) = app
        .send_with_key(Method::PATCH, &path, &key, Some(json!({ "enabled": true })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "session_required");

    let second = app
        .add_rule(
            None,
            json!({
                "name": "Delete with key",
                "eventKind": "movie.added",
                "promptTemplate": "Added",
            }),
        )
        .await;
    let second_id = second["id"].as_i64().unwrap();
    let (status, reply) = app
        .send_with_key(Method::DELETE, &format!("{RULES}/{second_id}"), &key, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (status, _) = app
        .owner(Method::GET, &format!("{RULES}/{second_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rule_crud_validates_input_and_needs_ai_manage() {
    let app = App::new().await;
    let (_, chat_cookie, _) = app.member("chat@example.com", &["ai:chat"]).await;
    let (status, _, reply) = app.send(Method::GET, RULES, Some(&chat_cookie), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "ai:manage");

    for (body, field) in [
        (
            json!({ "name": "Bad kind", "eventKind": "nope", "promptTemplate": "x" }),
            "eventKind",
        ),
        (
            json!({
                "name": "Bad filter",
                "eventKind": "movie.added",
                "filters": { "": 1 },
                "promptTemplate": "x"
            }),
            "filters",
        ),
        (
            json!({
                "name": "Bad tool",
                "eventKind": "movie.added",
                "promptTemplate": "x",
                "tools": ["no_such_tool"]
            }),
            "tools",
        ),
        (
            json!({
                "name": "Bad auto",
                "eventKind": "movie.added",
                "promptTemplate": "x",
                "tools": ["list_movies"],
                "autoApprove": ["list_movies"]
            }),
            "autoApprove",
        ),
        (
            json!({
                "name": "Destructive auto",
                "eventKind": "movie.added",
                "promptTemplate": "x",
                "tools": ["remove_queue_item"],
                "autoApprove": ["remove_queue_item"]
            }),
            "autoApprove",
        ),
        (
            json!({
                "name": "Bad range",
                "eventKind": "movie.added",
                "promptTemplate": "x",
                "maxRunsPerHour": 0
            }),
            "maxRunsPerHour",
        ),
    ] {
        let (status, reply) = app.owner(Method::POST, RULES, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }

    let rule = app
        .add_rule(
            None,
            json!({
                "name": "Alpha",
                "eventKind": "import.failed",
                "filters": { "movieId": 7 },
                "promptTemplate": "Failed {{title}}",
                "tools": ["list_movies"],
                "debounceSeconds": 5,
                "cooldownSeconds": 60,
                "maxRunsPerHour": 10,
            }),
        )
        .await;
    let id = rule["id"].as_i64().unwrap();
    assert_eq!(rule["enabled"], true);
    assert_eq!(rule["debounceSeconds"], 5);
    assert_eq!(rule["cooldownSeconds"], 60);
    assert_eq!(rule["maxRunsPerHour"], 10);

    let (status, listed) = app.owner(Method::GET, RULES, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let (status, one) = app.owner(Method::GET, &format!("{RULES}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["name"], "Alpha");

    let (status, patched) = app
        .owner(
            Method::PATCH,
            &format!("{RULES}/{id}"),
            Some(json!({
                "name": "Renamed",
                "enabled": false,
                "providerId": null,
                "cooldownSeconds": 120
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], "Renamed");
    assert_eq!(patched["enabled"], false);
    assert_eq!(patched["cooldownSeconds"], 120);
    assert_eq!(patched["debounceSeconds"], 5);

    let _second = app
        .add_rule(
            None,
            json!({
                "name": "Beta",
                "eventKind": "movie.added",
                "promptTemplate": "Added"
            }),
        )
        .await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{RULES}/{id}"),
            Some(json!({ "name": "Beta" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "name_taken");

    let (status, _) = app
        .owner(Method::DELETE, &format!("{RULES}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::GET, &format!("{RULES}/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app
        .owner(Method::GET, &format!("{RULES}/{id}/runs"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
