//! MCP over Streamable HTTP at `/mcp` with bearer API keys (issue #520).

use api::{AppState, mcp, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{movies, root_folders};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse";

struct App {
    router: Router,
    state: AppState,
    cookie: String,
    host: String,
    origin: String,
    _dir: TempDir,
}

impl App {
    async fn new(base_url: Option<&str>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", base_url).await.unwrap();
        let (host, origin) = match base_url {
            Some(url) => {
                let url = url::Url::parse(url).unwrap();
                let host = match url.port() {
                    Some(port) => format!("{}:{port}", url.host_str().unwrap()),
                    None => url.host_str().unwrap().to_owned(),
                };
                (host, url.origin().ascii_serialization())
            }
            None => (
                "unseenarr.test".to_owned(),
                "http://unseenarr.test".to_owned(),
            ),
        };
        let app = Self {
            router: router(state.clone()),
            state,
            cookie: String::new(),
            host,
            origin,
            _dir: dir,
        };
        let body = json!({
            "name": "Owner",
            "email": "owner@example.com",
            "password": PASSWORD,
        });
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/setup")
            .header(header::HOST, &app.host)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, headers, body) = app.send(request).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let cookie = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .expect("a session cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let mut app = app;
        app.cookie = cookie;
        app
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn json(&self, request: Request<Body>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(request).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    async fn key(&self, permissions: &[&str]) -> (String, i32) {
        let body = json!({ "name": "MCP client", "permissions": permissions });
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/me/api-keys")
            .header(header::HOST, &self.host)
            .header(header::ORIGIN, &self.origin)
            .header(header::COOKIE, &self.cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, _, body) = self.send(request).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        (
            reply["key"].as_str().unwrap().to_owned(),
            reply["apiKey"]["id"].as_i64().unwrap() as i32,
        )
    }

    async fn mcp_request(
        &self,
        path: &str,
        body: &Value,
        host: &str,
        origin: Option<&str>,
        session: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        if let Some(session) = session {
            builder = builder
                .header("Mcp-Session-Id", session)
                .header("MCP-Protocol-Version", "2025-11-25");
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(Body::from(body.to_string())).unwrap();
        self.send(request).await
    }

    /// Opens a session and returns its id.
    async fn session(&self, key: &str) -> String {
        let authorization = format!("Bearer {key}");
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        });
        let (status, headers, reply) = self
            .mcp_request(
                "/mcp",
                &body,
                &self.host,
                None,
                None,
                &[("Authorization", &authorization)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let session = headers
            .get("mcp-session-id")
            .expect("a session id")
            .to_str()
            .unwrap()
            .to_owned();
        let init = rpc(&reply);
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "{init}"
        );

        let initialized = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let (status, _, reply) = self
            .mcp_request(
                "/mcp",
                &initialized,
                &self.host,
                None,
                Some(&session),
                &[("Authorization", &authorization)],
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        session
    }

    async fn session_call(&self, key: &str, session: &str, body: &Value) -> Value {
        let authorization = format!("Bearer {key}");
        let (status, _, reply) = self
            .mcp_request(
                "/mcp",
                body,
                &self.host,
                None,
                Some(session),
                &[("Authorization", &authorization)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        rpc(&reply)
    }
}

fn rpc(body: &str) -> Value {
    let data = body
        .lines()
        .filter_map(|line| line.strip_prefix("data:").map(str::trim))
        .find(|data| !data.is_empty());
    match data {
        Some(data) => serde_json::from_str(data).unwrap_or_else(|error| {
            panic!("invalid JSON-RPC payload {data:?}: {error}\nbody: {body}")
        }),
        None => serde_json::from_str(body).unwrap_or(Value::Null),
    }
}

async fn seed_movie(state: &AppState) -> i32 {
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let root = root_folders::ActiveModel {
        path: Set("/movies-mcp-test".into()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    movies::ActiveModel {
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
    .insert(&state.db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
async fn mcp_requires_a_bearer_api_key() {
    let app = App::new(None).await;
    let (key, _) = app.key(&["library:read"]).await;
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    });

    // No key at all.
    let (status, _, _) = app
        .mcp_request("/mcp", &initialize, &app.host, None, None, &[])
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A valid session cookie is not a bearer key.
    let (status, _, _) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            Some(&app.origin),
            None,
            &[(header::COOKIE.as_str(), &app.cookie)],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Neither is ?apikey= or X-Api-Key.
    let query = format!("/mcp?apikey={key}");
    let (status, _, _) = app
        .mcp_request(&query, &initialize, &app.host, None, None, &[])
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("X-Api-Key", &key)],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A wrong or non-bearer Authorization value is refused too.
    let basic = format!("Basic {key}");
    let (status, _, _) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("Authorization", &basic)],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("Authorization", "Bearer not-a-key")],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The same body with a bearer key connects.
    let authorization = format!("Bearer {key}");
    let (status, headers, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("Authorization", &authorization)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(headers.contains_key("mcp-session-id"));
}

#[tokio::test]
async fn tools_list_is_filtered_and_list_movies_runs_and_is_audited() {
    let app = App::new(None).await;
    let movie_id = seed_movie(&app.state).await;
    let (reader_key, reader_id) = app.key(&["library:read"]).await;
    let (queue_key, queue_id) = app.key(&["queue:read"]).await;

    let session = app.session(&reader_key).await;
    let listed = app
        .session_call(
            &reader_key,
            &session,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        )
        .await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"list_movies"), "{names:?}");
    assert!(names.contains(&"get_movie"), "{names:?}");
    assert!(names.contains(&"get_health"), "{names:?}");

    let called = app
        .session_call(
            &reader_key,
            &session,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_movies", "arguments": {} }
            }),
        )
        .await;
    assert_eq!(called["result"]["isError"], json!(false), "{called}");
    let text = called["result"]["content"][0]["text"].as_str().unwrap();
    let movies: Value = serde_json::from_str(text).unwrap();
    assert_eq!(movies.as_array().unwrap().len(), 1);
    assert_eq!(movies[0]["id"], movie_id);
    assert_eq!(movies[0]["title"], "The Matrix");

    let (status, audit) = app
        .json(
            Request::get("/api/v1/audit-log?action=mcp.tool_called")
                .header(header::HOST, &app.host)
                .header(header::COOKIE, &app.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["apiKeyId"], reader_id);
    assert_eq!(audit["items"][0]["targetId"], "list_movies");

    // A key without library:read does not see the movie tools and cannot call them.
    let queue_session = app.session(&queue_key).await;
    let listed = app
        .session_call(
            &queue_key,
            &queue_session,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        )
        .await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["get_health"]);

    let denied = app
        .session_call(
            &queue_key,
            &queue_session,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_movies", "arguments": {} }
            }),
        )
        .await;
    assert_eq!(denied["result"]["isError"], json!(true), "{denied}");
    let (status, audit) = app
        .json(
            Request::get("/api/v1/audit-log?action=mcp.tool_denied")
                .header(header::HOST, &app.host)
                .header(header::COOKIE, &app.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["apiKeyId"], queue_id);
    assert_eq!(audit["items"][0]["targetId"], "list_movies");
}

#[tokio::test]
async fn tool_errors_and_unknown_tools_are_reported_and_audited() {
    let app = App::new(None).await;
    let (key, key_id) = app.key(&["library:read"]).await;
    let session = app.session(&key).await;

    let bad_args = app
        .session_call(
            &key,
            &session,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_movie", "arguments": {} }
            }),
        )
        .await;
    assert_eq!(bad_args["result"]["isError"], json!(true), "{bad_args}");
    let text = bad_args["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("invalid arguments"), "{text}");

    let unknown = app
        .session_call(
            &key,
            &session,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "no_such_tool", "arguments": {} }
            }),
        )
        .await;
    assert_eq!(unknown["error"]["code"], json!(-32601), "{unknown}");

    let (status, audit) = app
        .json(
            Request::get("/api/v1/audit-log?action=mcp.tool_called")
                .header(header::HOST, &app.host)
                .header(header::COOKIE, &app.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["apiKeyId"], key_id);

    let (status, audit) = app
        .json(
            Request::get("/api/v1/audit-log?action=mcp.tool_denied")
                .header(header::HOST, &app.host)
                .header(header::COOKIE, &app.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["apiKeyId"], key_id);
}

#[tokio::test]
async fn mcp_validates_host_and_origin() {
    let app = App::new(Some("https://unseenarr.example.com")).await;
    let (key, _) = app.key(&["library:read"]).await;
    let authorization = format!("Bearer {key}");
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    });
    let auth = [("Authorization", authorization.as_str())];

    // Matching Host and Origin pass.
    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            "unseenarr.example.com",
            Some("https://unseenarr.example.com"),
            None,
            &auth,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A foreign Origin is refused.
    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            "unseenarr.example.com",
            Some("https://evil.example.com"),
            None,
            &auth,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_origin");

    // A foreign Host is refused.
    let (status, _, body) = app
        .mcp_request("/mcp", &initialize, "evil.example.com", None, None, &auth)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_host");

    // A malformed Host is refused.
    let (status, _, body) = app
        .mcp_request("/mcp", &initialize, "evil.example/path", None, None, &auth)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_host");
}

#[tokio::test]
async fn mcp_without_a_base_url_compares_origin_with_host() {
    let app = App::new(None).await;
    let (key, _) = app.key(&["library:read"]).await;
    let authorization = format!("Bearer {key}");
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    });
    let auth = [("Authorization", authorization.as_str())];

    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            "unseenarr.test",
            Some("http://unseenarr.test"),
            None,
            &auth,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            "unseenarr.test",
            Some("http://evil.test"),
            None,
            &auth,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_origin");

    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            "unseenarr.test",
            Some("null"),
            None,
            &auth,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_origin");
}

#[tokio::test]
async fn mcp_can_be_disabled_with_the_setting() {
    let app = App::new(None).await;
    let (key, _) = app.key(&["library:read"]).await;
    let authorization = format!("Bearer {key}");
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    });

    db::settings::set_bool(&app.state.db, mcp::ENABLED_KEY, false)
        .await
        .unwrap();
    let (status, _, _) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("Authorization", &authorization)],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    db::settings::set_bool(&app.state.db, mcp::ENABLED_KEY, true)
        .await
        .unwrap();
    let (status, _, body) = app
        .mcp_request(
            "/mcp",
            &initialize,
            &app.host,
            None,
            None,
            &[("Authorization", &authorization)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
