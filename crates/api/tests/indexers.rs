use std::time::Duration;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use chrono::Utc;

use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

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

const PATH: &str = "/api/v1/indexers";
const KEY: &str = "sup3r-s3cret-key";

fn body(name: &str) -> Value {
    json!({ "name": name, "url": "http://indexer.test/api", "apiKey": KEY })
}

async fn create(app: &App, name: &str) -> i64 {
    let (status, reply) = app.owner(Method::POST, PATH, Some(body(name))).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

#[tokio::test]
async fn create_get_list_update_and_delete() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");

    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["kind"], "torznab");
    assert_eq!(reply["priority"], 25);
    assert!(reply["proxyId"].is_null(), "{reply}");
    assert_eq!(reply["minimumDelaySeconds"], 0);
    assert_eq!(reply["queryLimit"], 0);
    assert_eq!(reply["queryLimitPeriod"], "day");
    assert_eq!(reply["grabLimit"], 0);
    assert_eq!(reply["grabLimitPeriod"], "day");
    assert_eq!(reply["requestTimeoutSeconds"], 30);
    assert_eq!(reply["seedRule"], "both");
    assert_eq!(reply["consecutiveFailures"], 0);
    assert!(reply["backoffUntil"].is_null(), "{reply}");
    assert_eq!(reply["enabled"], true);
    assert_eq!(reply["enableRss"], true);
    assert_eq!(reply["enableAutomaticSearch"], true);
    assert_eq!(reply["enableInteractiveSearch"], true);
    assert_eq!(reply["enableCrossSeed"], false);
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["apiKeyMustBeReentered"], false);
    assert_eq!(reply["tags"], json!([]));

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "priority": 10,
                "categories": [2000, 2040],
                "minimumDelaySeconds": 300,
                "enabled": false,
                "enableRss": false,
                "enableAutomaticSearch": false,
                "enableInteractiveSearch": false,
                "enableCrossSeed": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["priority"], 10);
    assert_eq!(reply["minimumDelaySeconds"], 300);
    assert_eq!(reply["categories"], json!([2000, 2040]));
    assert_eq!(reply["enabled"], false);
    assert_eq!(reply["enableRss"], false);
    assert_eq!(reply["enableAutomaticSearch"], false);
    assert_eq!(reply["enableInteractiveSearch"], false);
    assert_eq!(reply["enableCrossSeed"], true);

    create(&app, "Beta").await;
    let (_, reply) = app.owner(Method::GET, PATH, None).await;
    let names: Vec<_> = reply
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alpha", "Beta"]);

    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_api_key_is_never_returned_or_logged_and_a_rename_keeps_it() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");

    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model
        .api_key;
    assert!(!stored.contains(KEY), "stored encrypted");
    let key_before = db::secret::decrypt(&app.state.secrets, &stored).unwrap();
    assert_eq!(key_before.expose(), KEY);

    let (status, patched) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": "Renamed" })))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, one) = app.owner(Method::GET, &path, None).await;
    let (_, all) = app.owner(Method::GET, PATH, None).await;
    let (_, created) = app.owner(Method::POST, PATH, Some(body("Other"))).await;
    let (status, changed) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "apiKey": "brand-new-key" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, audit) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    assert_eq!(status, StatusCode::OK);
    for reply in [&patched, &one, &all, &created, &changed, &audit] {
        let text = reply.to_string();
        assert!(
            !text.contains(KEY) && !text.contains("brand-new-key"),
            "{text}"
        );
    }
    assert!(audit.to_string().contains("indexer.updated"));

    // The rename kept the key; the later update replaced it.
    let after_rename = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model
        .api_key;
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &after_rename)
            .unwrap()
            .expose(),
        "brand-new-key"
    );
}

#[tokio::test]
async fn a_name_only_update_keeps_the_stored_key() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let key = |app: &App| {
        let db = app.state.db.clone();
        async move {
            db::indexers::find(&db, id as i32)
                .await
                .unwrap()
                .unwrap()
                .model
                .api_key
        }
    };
    let before = key(&app).await;
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "name": "Renamed" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let after = key(&app).await;
    assert_eq!(before, after);
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &after)
            .unwrap()
            .expose(),
        KEY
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
        ("url", json!({ "url": "ftp://x.test/" })),
        ("url", json!({ "url": "http://169.254.169.254/" })),
        ("url", json!({ "url": "not a url" })),
        ("apiKey", json!({ "apiKey": " " })),
        ("priority", json!({ "priority": 0 })),
        ("priority", json!({ "priority": 51 })),
        ("minimumDelaySeconds", json!({ "minimumDelaySeconds": -1 })),
        (
            "minimumDelaySeconds",
            json!({ "minimumDelaySeconds": 86401 }),
        ),
        ("queryLimit", json!({ "queryLimit": -1 })),
        ("queryLimit", json!({ "queryLimit": 1_000_001 })),
        ("queryLimitPeriod", json!({ "queryLimitPeriod": "week" })),
        ("grabLimit", json!({ "grabLimit": -1 })),
        ("grabLimit", json!({ "grabLimit": 1_000_001 })),
        ("grabLimitPeriod", json!({ "grabLimitPeriod": "week" })),
        (
            "requestTimeoutSeconds",
            json!({ "requestTimeoutSeconds": 0 }),
        ),
        (
            "requestTimeoutSeconds",
            json!({ "requestTimeoutSeconds": 301 }),
        ),
        ("minimumSeeders", json!({ "minimumSeeders": -1 })),
        ("seedRatio", json!({ "seedRatio": -0.5 })),
        ("seedTimeMinutes", json!({ "seedTimeMinutes": -1 })),
        (
            "seasonPackSeedTimeMinutes",
            json!({ "seasonPackSeedTimeMinutes": -1 }),
        ),
        ("seedRule", json!({ "seedRule": "maybe" })),
        ("kind", json!({ "kind": "rss" })),
        ("tags", json!({ "tags": [999] })),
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
}

#[tokio::test]
async fn seed_goals_and_minimum_seeders_round_trip_and_clear() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Seeded",
                "url": "http://indexer.test/api",
                "apiKey": KEY,
                "minimumSeeders": 5,
                "seedRatio": 1.5,
                "seedTimeMinutes": 120,
                "seasonPackSeedTimeMinutes": 240,
                "seedRule": "either",
                "preferMagnet": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["minimumSeeders"], 5);
    assert_eq!(reply["seedRatio"], 1.5);
    assert_eq!(reply["seedTimeMinutes"], 120);
    assert_eq!(reply["seasonPackSeedTimeMinutes"], 240);
    assert_eq!(reply["seedRule"], "either");
    assert_eq!(reply["preferMagnet"], true);
    let path = format!("{PATH}/{}", reply["id"]);

    // Null clears a nullable goal and an absent field keeps the stored one.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "seedRatio": null,
                "minimumSeeders": null,
                "seedTimeMinutes": 60,
                "seedRule": "both",
                "preferMagnet": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["seedRatio"].is_null(), "{reply}");
    assert!(reply["minimumSeeders"].is_null(), "{reply}");
    assert_eq!(reply["seedTimeMinutes"], 60);
    assert_eq!(reply["seasonPackSeedTimeMinutes"], 240);
    assert_eq!(reply["seedRule"], "both");
    assert_eq!(reply["preferMagnet"], false);
}

#[tokio::test]
async fn seed_rule_rejects_null_in_patch_and_bulk_edit() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "seedRule": null })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "seedRule");

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "seedRule": null })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "seedRule");

    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["seedRule"], "both");
}

#[tokio::test]
async fn a_negative_zero_seed_ratio_is_stored_as_zero() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Zero ratio",
                "url": "http://indexer.test/api",
                "apiKey": KEY,
                "seedRatio": -0.0
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let ratio = reply["seedRatio"].as_f64().unwrap();
    assert_eq!(ratio, 0.0);
    assert!(ratio.is_sign_positive(), "{reply}");
}

#[tokio::test]
async fn tags_are_set_and_replaced() {
    let app = App::new().await;
    let tag = db::entities::tags::ActiveModel {
        label: Set("4k".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let mut request = body("Alpha");
    request["tags"] = json!([tag.id]);
    let (status, reply) = app.owner(Method::POST, PATH, Some(request)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["tags"], json!([tag.id]));

    let (_, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{}", reply["id"]),
            Some(json!({ "tags": [] })),
        )
        .await;
    assert_eq!(reply["tags"], json!([]));
}

#[tokio::test]
async fn reading_needs_indexers_read_and_writing_needs_indexers_manage() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let (_, reader, _) = app.member("reader@example.com", &["indexers:read"]).await;
    let path = format!("{PATH}/{id}");

    for (method, path, payload) in [
        (Method::GET, PATH.to_owned(), None),
        (Method::GET, path.clone(), None),
    ] {
        let (status, _, _) = app.send(method, &path, Some(&reader), payload).await;
        assert_eq!(status, StatusCode::OK);
    }
    for (method, path, payload) in [
        (Method::POST, PATH.to_owned(), Some(body("New"))),
        (Method::PATCH, path.clone(), Some(json!({ "name": "x" }))),
        (Method::DELETE, path.clone(), None),
        (Method::POST, format!("{path}/test"), None),
        (
            Method::POST,
            format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id] })),
        ),
        (
            Method::POST,
            format!("{PATH}/bulk-delete"),
            Some(json!({ "ids": [id] })),
        ),
        (
            Method::POST,
            format!("{PATH}/test"),
            Some(json!({ "ids": [id] })),
        ),
    ] {
        let (status, _, reply) = app.send(method, &path, Some(&reader), payload).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply["requiredPermission"], "indexers:manage");
    }
}

const CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const FEED: &str = include_str!("../../../fixtures/torznab/jackett_movie.xml");
const REJECTED: &str = include_str!("../../../fixtures/torznab/error_credentials.xml");

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string(body)
}

async fn indexer_at(app: &App, name: &str, server: &MockServer, key: &str) -> i64 {
    let mut request = body(name);
    request["url"] = json!(server.uri());
    request["apiKey"] = json!(key);
    let (status, reply) = app.owner(Method::POST, PATH, Some(request)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

#[tokio::test]
async fn the_test_button_reports_what_the_indexer_can_do() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "good-key"))
        .respond_with(xml(CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(FEED))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Local", &server, "good-key").await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["movieSearch"], true);
    assert_eq!(reply["tvSearch"], true);
    assert_eq!(reply["imdbId"], true);
    assert_eq!(reply["tmdbId"], true);
    assert_eq!(reply["tvdbId"], true);
    assert!(
        reply["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == 2000 && c["name"] == "Movies")
    );
}

#[tokio::test]
async fn the_test_button_names_a_wrong_api_key() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(REJECTED))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Local", &server, "wrong-key").await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_api_key_rejected");
    assert!(!reply.to_string().contains("wrong-key"));
}

#[tokio::test]
async fn the_test_button_reports_an_unreachable_indexer_and_unknown_ids() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let id = indexer_at(&app, "Local", &server, "k").await;
    drop(server);
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_unavailable");
    assert!(!reply.to_string().contains("apikey"));

    let (status, _) = app
        .owner(Method::POST, &format!("{PATH}/999/test"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_test_button_names_a_rate_limited_indexer() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Local", &server, "k").await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_rate_limited");

    // The failed test backs the indexer off for the stated wait.
    let (status, reply) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["consecutiveFailures"], 1);
    assert!(
        !reply["backoffUntil"].as_str().unwrap().is_empty(),
        "{reply}"
    );
}

#[tokio::test]
async fn a_successful_test_clears_a_backoff() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "good-key"))
        .respond_with(xml(CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(FEED))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Local", &server, "good-key").await;

    // Simulate an earlier rate-limited search: a test is explicit enough
    // to run anyway, and its success resets the back-off (issue #336).
    db::indexers::record_failure(
        &app.state.db,
        id as i32,
        Some(Duration::from_secs(120)),
        Utc::now(),
    )
    .await
    .unwrap()
    .unwrap();

    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["consecutiveFailures"], 0);
    assert!(reply["backoffUntil"].is_null(), "{reply}");
}

#[tokio::test]
async fn an_unreadable_stored_key_must_be_entered_again() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let id = indexer_at(&app, "Local", &server, "k").await;
    let other = db::secret::SecretKey::derive("another root secret");
    let foreign = db::secret::encrypt(&other, &db::secret::Secret::new("k"));
    let mut model: db::entities::indexers::ActiveModel =
        db::entities::indexers::Entity::find_by_id(id as i32)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    model.api_key = Set(foreign);
    model.update(&app.state.db).await.unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "indexer_api_key_unreadable");
}

#[tokio::test]
async fn a_query_limit_refuses_the_test_button_and_says_when_it_opens_again() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "good-key"))
        .respond_with(xml(CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(FEED))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Mock", &server, "good-key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "queryLimit": 1, "queryLimitPeriod": "hour" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["queryLimit"], 1);
    assert_eq!(reply["queryLimitPeriod"], "hour");

    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let requests = server.received_requests().await.unwrap().len();

    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{reply}");
    assert_eq!(reply["code"], "indexer_query_limit");
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.contains("Query limit reached (1 per hour)"),
        "{detail}"
    );
    assert!(detail.contains("available again at"), "{detail}");
    assert_eq!(server.received_requests().await.unwrap().len(), requests);
    let (status, indexer) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["consecutiveFailures"], 0);
    assert!(indexer["backoffUntil"].is_null(), "{indexer}");
}

#[tokio::test]
async fn the_request_timeout_bounds_the_calls_of_an_indexer() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(CAPS).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Mock", &server, "good-key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "requestTimeoutSeconds": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["requestTimeoutSeconds"], 1);

    let started = std::time::Instant::now();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "indexer_unavailable");
    assert!(
        elapsed < Duration::from_secs(4),
        "the request took {elapsed:?}"
    );
}

const NEWZNAB_CAPS: &str = include_str!("../../../fixtures/newznab/nzbgeek_caps.xml");
const NEWZNAB_FEED: &str = include_str!("../../../fixtures/newznab/nzbgeek_movie.xml");
const NEWZNAB_REJECTED: &str = include_str!("../../../fixtures/newznab/error_credentials.xml");
const NEWZNAB_RATE_LIMITED: &str = include_str!("../../../fixtures/newznab/error_rate_limit.xml");

async fn newznab_indexer_at(app: &App, name: &str, server: &MockServer, token: &str) -> i64 {
    let payload = json!({
        "name": name,
        "kind": "newznab",
        "url": server.uri(),
        "apiKey": token,
    });
    let (status, reply) = app.owner(Method::POST, PATH, Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

#[tokio::test]
async fn newznab_indexers_create_list_update_and_keep_keys_write_only() {
    let app = App::new().await;
    let initial_token = "nzb-initial-token";
    let rotated_token = "nzb-rotated-token";

    create(&app, "Alpha").await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Geek",
                "kind": "newznab",
                "url": "https://api.nzbgeek.example/api",
                "apiKey": initial_token,
                "categories": [2000, 2040],
                "priority": 15,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["kind"], "newznab");
    assert_eq!(created["hasApiKey"], true);
    assert_eq!(created["apiKeyMustBeReentered"], false);
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");

    let (status, one) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["kind"], "newznab");
    assert_eq!(one["priority"], 15);
    assert_eq!(one["categories"], json!([2000, 2040]));

    let (status, all) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK);
    let kinds: Vec<_> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["name"].as_str().unwrap(),
                item["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds, [("Alpha", "torznab"), ("Geek", "newznab")]);

    let (status, updated) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "name": "Geek HD", "priority": 8, "apiKey": rotated_token })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Geek HD");
    assert_eq!(updated["kind"], "newznab");
    assert_eq!(updated["priority"], 8);

    let (status, audit) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    assert_eq!(status, StatusCode::OK);
    for reply in [&created, &one, &all, &updated, &audit] {
        let text = reply.to_string();
        assert!(
            !text.contains(initial_token) && !text.contains(rotated_token),
            "{text}"
        );
    }

    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model
        .api_key;
    assert!(!stored.contains(rotated_token));
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &stored)
            .unwrap()
            .expose(),
        rotated_token
    );
}

#[tokio::test]
async fn newznab_test_reports_caps_and_maps_error_responses() {
    let app = App::new().await;
    let fixture_token = "nzb-valid-token";

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", fixture_token))
        .respond_with(xml(NEWZNAB_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "1"))
        .and(query_param("apikey", fixture_token))
        .respond_with(xml(NEWZNAB_FEED))
        .mount(&server)
        .await;
    let id = newznab_indexer_at(&app, "Geek", &server, fixture_token).await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["movieSearch"], true);
    assert_eq!(reply["tvSearch"], true);
    assert_eq!(reply["textSearch"], true);
    assert_eq!(reply["imdbId"], true);
    assert_eq!(reply["tmdbId"], true);
    assert_eq!(reply["tvdbId"], true);
    assert!(
        reply["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == 2000 && c["name"] == "Movies")
    );

    let rejected_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(NEWZNAB_REJECTED))
        .mount(&rejected_server)
        .await;
    let bad_token = "nzb-bad-token";
    let rejected_id = newznab_indexer_at(&app, "BadGeek", &rejected_server, bad_token).await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{rejected_id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_api_key_rejected");
    assert!(!reply.to_string().contains(bad_token));

    let limited_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(NEWZNAB_RATE_LIMITED))
        .mount(&limited_server)
        .await;
    let limited_id = newznab_indexer_at(&app, "LimitedGeek", &limited_server, "k").await;
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{limited_id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_rate_limited");

    let closed_server = MockServer::start().await;
    let closed_id = newznab_indexer_at(&app, "OfflineGeek", &closed_server, "k").await;
    drop(closed_server);
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{closed_id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["code"], "indexer_unavailable");
    assert!(!reply.to_string().contains("apikey"));
}

#[tokio::test]
async fn assigning_a_proxy_checks_it_exists_and_can_be_cleared() {
    let app = App::new().await;
    let id = create(&app, "Proxied").await;
    let path = format!("{PATH}/{id}");

    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "proxyId": 999 })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "proxyId");

    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Unknown proxy",
                "url": "http://indexer.test/api",
                "apiKey": KEY,
                "proxyId": 999,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "proxyId");

    let (status, proxy) = app
        .owner(
            Method::POST,
            "/api/v1/proxies",
            Some(json!({ "name": "Work", "url": "http://proxy.example:3128" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{proxy}");
    let proxy_id = proxy["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "proxyId": proxy_id })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["proxyId"], proxy_id);

    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": "Renamed" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["proxyId"], proxy_id,
        "an absent field keeps the proxy"
    );

    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "proxyId": null })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["proxyId"].is_null());
}

#[tokio::test]
async fn bulk_edit_changes_only_the_given_fields() {
    let app = App::new().await;
    let first = create(&app, "Alpha").await;
    let second = create(&app, "Beta").await;
    let tag = db::entities::tags::ActiveModel {
        label: Set("4k".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, proxy) = app
        .owner(
            Method::POST,
            "/api/v1/proxies",
            Some(json!({ "name": "Work", "url": "http://proxy.example:3128" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{proxy}");
    let proxy_id = proxy["id"].as_i64().unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({
                "ids": [second, first, second],
                "priority": 5,
                "enabled": false,
                "proxyId": proxy_id,
                "enableRss": false,
                "addTags": [tag.id],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changed = reply.as_array().unwrap();
    assert_eq!(changed.len(), 2, "duplicates are ignored: {reply}");
    assert_eq!(changed[0]["id"].as_i64().unwrap(), second);
    assert_eq!(changed[1]["id"].as_i64().unwrap(), first);
    for indexer in changed {
        assert_eq!(indexer["priority"], 5);
        assert_eq!(indexer["enabled"], false);
        assert_eq!(indexer["proxyId"], proxy_id);
        assert_eq!(indexer["enableRss"], false);
        assert_eq!(indexer["tags"], json!([tag.id]));
        assert_eq!(
            indexer["enableAutomaticSearch"], true,
            "absent keeps stored"
        );
        assert_eq!(
            indexer["enableInteractiveSearch"], true,
            "absent keeps stored"
        );
        assert_eq!(indexer["minimumDelaySeconds"], 0, "absent keeps stored");
        assert_eq!(
            indexer["url"], "http://indexer.test/api",
            "absent keeps stored"
        );
    }

    // An explicit null clears the proxy; absent fields still keep their values.
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [first], "proxyId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply[0]["proxyId"].is_null());
    assert_eq!(reply[0]["enabled"], false, "absent keeps stored");
    assert_eq!(reply[0]["tags"], json!([tag.id]));

    // addTags and removeTags apply to the stored set; an id in both is removed.
    let other = db::entities::tags::ActiveModel {
        label: Set("hd".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({
                "ids": [first, second],
                "addTags": [tag.id, other.id],
                "removeTags": [tag.id],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for indexer in reply.as_array().unwrap() {
        assert_eq!(indexer["tags"], json!([other.id]));
    }

    // Limits, timeout and seed goals apply together; an explicit null clears a seed goal.
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({
                "ids": [first, second],
                "queryLimit": 100,
                "queryLimitPeriod": "hour",
                "grabLimit": 5,
                "grabLimitPeriod": "day",
                "requestTimeoutSeconds": 45,
                "minimumSeeders": 3,
                "seedRatio": 1.5,
                "seedTimeMinutes": 120,
                "seasonPackSeedTimeMinutes": 240,
                "preferMagnet": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for indexer in reply.as_array().unwrap() {
        assert_eq!(indexer["queryLimit"], 100);
        assert_eq!(indexer["queryLimitPeriod"], "hour");
        assert_eq!(indexer["grabLimit"], 5);
        assert_eq!(indexer["grabLimitPeriod"], "day");
        assert_eq!(indexer["requestTimeoutSeconds"], 45);
        assert_eq!(indexer["minimumSeeders"], 3);
        assert_eq!(indexer["seedRatio"], 1.5);
        assert_eq!(indexer["seedTimeMinutes"], 120);
        assert_eq!(indexer["seasonPackSeedTimeMinutes"], 240);
        assert_eq!(indexer["preferMagnet"], false);
    }
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({
                "ids": [first],
                "minimumSeeders": null,
                "seedRatio": null,
                "seedTimeMinutes": null,
                "seasonPackSeedTimeMinutes": null,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply[0]["minimumSeeders"].is_null());
    assert!(reply[0]["seedRatio"].is_null());
    assert!(reply[0]["seedTimeMinutes"].is_null());
    assert!(reply[0]["seasonPackSeedTimeMinutes"].is_null());
    assert_eq!(reply[0]["queryLimit"], 100, "absent keeps stored");
}

#[tokio::test]
async fn bulk_priority_edit_keeps_limits_timeout_and_seed_goals() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "queryLimit": 10,
                "queryLimitPeriod": "hour",
                "grabLimit": 4,
                "grabLimitPeriod": "day",
                "requestTimeoutSeconds": 45,
                "minimumSeeders": 3,
                "seedRatio": 1.5,
                "seedTimeMinutes": 120,
                "seasonPackSeedTimeMinutes": 240,
                "seedRule": "either",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "priority": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["priority"], 5, "{reply}");
    assert_eq!(reply[0]["queryLimit"], 10, "{reply}");
    assert_eq!(reply[0]["queryLimitPeriod"], "hour", "{reply}");
    assert_eq!(reply[0]["grabLimit"], 4, "{reply}");
    assert_eq!(reply[0]["grabLimitPeriod"], "day", "{reply}");
    assert_eq!(reply[0]["requestTimeoutSeconds"], 45, "{reply}");
    assert_eq!(reply[0]["minimumSeeders"], 3, "{reply}");
    assert_eq!(reply[0]["seedRatio"], 1.5, "{reply}");
    assert_eq!(reply[0]["seedTimeMinutes"], 120, "{reply}");
    assert_eq!(reply[0]["seasonPackSeedTimeMinutes"], 240, "{reply}");
    assert_eq!(reply[0]["seedRule"], "either", "{reply}");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "queryLimit": 11,
                "minimumSeeders": 4,
                "seedRatio": 2.0,
                "seedTimeMinutes": 130,
                "seasonPackSeedTimeMinutes": 250,
                "seedRule": "both",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["seedRule"], "both", "{reply}");
    let filter = db::audit::Filter {
        action: Some("indexer.updated".into()),
        ..Default::default()
    };
    let (rows, _) = db::audit::list(&app.state.db, &filter, 1, 50)
        .await
        .unwrap();
    let data = rows[0].data.clone().unwrap();
    for field in [
        "queryLimit",
        "minimumSeeders",
        "seedRatio",
        "seedTimeMinutes",
        "seasonPackSeedTimeMinutes",
        "seedRule",
    ] {
        assert!(
            data.get(field).is_some(),
            "single edit audits {field}: {data}"
        );
    }
}

#[tokio::test]
async fn bulk_edit_replaces_and_clears_tags_and_audits_only_changes() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let tag = db::entities::tags::ActiveModel {
        label: Set("4k".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "tags": [tag.id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["tags"], json!([tag.id]));
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "tags": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["tags"], json!([]));

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "removeTags": [999] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "removeTags", "{reply}");
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "priority": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "priority", "{reply}");

    let filter = db::audit::Filter {
        action: Some("indexer.updated".into()),
        ..Default::default()
    };
    let (_, before) = db::audit::list(&app.state.db, &filter, 1, 50)
        .await
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, after) = db::audit::list(&app.state.db, &filter, 1, 50)
        .await
        .unwrap();
    assert_eq!(after, before, "an empty bulk patch writes no audit event");

    let (status, _) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "priority": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (rows, total) = db::audit::list(&app.state.db, &filter, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, before + 1);
    let data = rows[0].data.clone().unwrap();
    assert_eq!(data["priority"]["new"], 7, "{data}");
}

#[tokio::test]
async fn bulk_edit_with_a_bad_id_or_field_changes_nothing() {
    let app = App::new().await;
    let id = create(&app, "Alpha").await;
    let path = format!("{PATH}/{id}");

    for payload in [
        json!({ "ids": [id, 999], "priority": 10 }),
        json!({ "ids": [], "priority": 10 }),
        json!({ "ids": [id], "priority": 51 }),
        json!({ "ids": [id], "tags": [999] }),
        json!({ "ids": [id], "addTags": [999] }),
        json!({ "ids": [id], "removeTags": [999] }),
        json!({ "ids": [id], "priority": 0 }),
        json!({ "ids": [id], "proxyId": 999 }),
        json!({ "ids": [id], "queryLimit": -1 }),
        json!({ "ids": [id], "queryLimitPeriod": "week" }),
        json!({ "ids": [id], "requestTimeoutSeconds": 0 }),
        json!({ "ids": [id], "minimumSeeders": -1 }),
        json!({ "ids": [id], "seedRatio": -0.5 }),
    ] {
        let expected = if payload["ids"] == json!([id, 999]) {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        let (status, reply) = app
            .owner(
                Method::POST,
                &format!("{PATH}/bulk-edit"),
                Some(payload.clone()),
            )
            .await;
        assert_eq!(status, expected, "{payload}: {reply}");
        let (_, stored) = app.owner(Method::GET, &path, None).await;
        assert_eq!(stored["priority"], 25, "{payload} changed nothing");
        assert_eq!(stored["tags"], json!([]));
    }

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "priority": 51 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply["errors"][0]["field"], "priority");

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({ "ids": [id], "tags": [1], "addTags": [1] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply["errors"][0]["field"], "tags");
}

#[tokio::test]
async fn bulk_delete_removes_every_named_indexer_or_none() {
    let app = App::new().await;
    let first = create(&app, "Alpha").await;
    let second = create(&app, "Beta").await;
    let third = create(&app, "Gamma").await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-delete"),
            Some(json!({ "ids": [first, 999] })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    let (_, listed) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(listed.as_array().unwrap().len(), 3, "nothing was deleted");

    for ids in [json!([]), json!([0]), json!([first, -1])] {
        let (status, reply) = app
            .owner(
                Method::POST,
                &format!("{PATH}/bulk-delete"),
                Some(json!({ "ids": ids })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    }

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-delete"),
            Some(json!({ "ids": [second, first, second] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply,
        json!([
            { "id": second, "name": "Beta" },
            { "id": first, "name": "Alpha" },
        ])
    );
    let (status, _) = app
        .owner(Method::GET, &format!("{PATH}/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = app
        .owner(Method::GET, &format!("{PATH}/{second}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, reply) = app
        .owner(Method::GET, &format!("{PATH}/{third}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the unnamed indexer stays: {reply}");
}

#[tokio::test]
async fn bulk_delete_invalidates_the_caps_cache() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(CAPS))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .respond_with(xml(FEED))
        .expect(2)
        .mount(&server)
        .await;
    let id = indexer_at(&app, "Keys", &server, "good-key").await;
    let search = "/api/v1/releases/search?query=matrix";
    let (status, _, _) = app.send(Method::GET, search, Some(&app.owner), None).await;
    assert_eq!(status, StatusCode::OK);

    let stored = db::entities::indexers::Entity::find_by_id(id as i32)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-delete"),
            Some(json!({ "ids": [id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.id = Set(id as i32);
    active.insert(&app.state.db).await.unwrap();

    let (status, _, _) = app.send(Method::GET, search, Some(&app.owner), None).await;
    assert_eq!(status, StatusCode::OK);
    server.verify().await;
}

#[tokio::test]
async fn bulk_test_reports_each_indexer_and_keeps_going_after_a_failure() {
    let app = App::new().await;
    let good_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "good-key"))
        .respond_with(xml(CAPS))
        .mount(&good_server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(FEED))
        .mount(&good_server)
        .await;
    let good = indexer_at(&app, "GoodLocal", &good_server, "good-key").await;
    let bad_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(REJECTED))
        .mount(&bad_server)
        .await;
    let bad = indexer_at(&app, "BadLocal", &bad_server, "bad-key").await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/test"),
            Some(json!({ "ids": [good, bad, 999, good] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let outcomes = reply.as_array().unwrap();
    assert_eq!(outcomes.len(), 3, "duplicates are ignored: {reply}");
    assert_eq!(outcomes[0]["id"].as_i64().unwrap(), good);
    assert_eq!(outcomes[0]["result"]["movieSearch"], true);
    assert!(outcomes[0].get("problem").is_none(), "{reply}");
    assert_eq!(outcomes[1]["id"].as_i64().unwrap(), bad);
    assert_eq!(outcomes[1]["problem"]["code"], "indexer_api_key_rejected");
    assert!(outcomes[1].get("result").is_none(), "{reply}");
    assert_eq!(outcomes[2]["id"], 999);
    assert_eq!(outcomes[2]["problem"]["code"], "not_found");

    let (status, _) = app
        .owner(
            Method::POST,
            &format!("{PATH}/test"),
            Some(json!({ "ids": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn bulk_test_spaces_requests_by_the_minimum_delay() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "good-key"))
        .respond_with(xml(CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(FEED))
        .mount(&server)
        .await;
    let mut request = body("Spaced");
    request["url"] = json!(server.uri());
    request["apiKey"] = json!("good-key");
    request["minimumDelaySeconds"] = json!(1);
    let (status, reply) = app.owner(Method::POST, PATH, Some(request)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let id = reply["id"].as_i64().unwrap();

    let started = std::time::Instant::now();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/test"),
            Some(json!({ "ids": [id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["result"]["movieSearch"], true, "{reply}");
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "the test waits for the indexer delay: {:?}",
        started.elapsed()
    );
}

const CARDIGANN_YAML: &str = r#"id: tracker
name: Tracker
description: A cardigann test definition
language: en-US
type: public
encoding: UTF-8
links:
  - __LINK__
legacylinks:
  - https://old.tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings:
  - name: username
    label: Username
    type: text
  - name: password
    type: password
  - name: apikey
    type: text
  - name: sort
    type: select
    default: created
    options:
      created: Created
      seeded: Seeders
  - name: freeleech
    type: checkbox
    default: "false"
  - name: note
    type: text
    default: ""
  - name: token_mode
    type: select
    options:
      plain: Plain
      strong: Strong
  - name: secret_flag
    type: checkbox
  - name: hint
    type: info
search:
  path: search
  inputs:
    key: "{{ .Config.apikey }}"
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.cat
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;

fn cardigann_yaml(link: &str) -> String {
    CARDIGANN_YAML.replace("__LINK__", link)
}

async fn add_definition(app: &App, id: &str, yaml: &str) {
    let counts = db::definitions::sync(
        &app.state.db,
        Some(db::definitions::SourceInput {
            values: vec![db::definitions::Values {
                definition_id: id.to_owned(),
                name: "Tracker".to_owned(),
                description: "A test tracker".to_owned(),
                schema_version: 11,
                source: db::definitions::CUSTOM.to_owned(),
                content: yaml.to_owned(),
                content_hash: format!("hash-{id}"),
                source_commit: None,
                replaces: Vec::new(),
            }],
            errors: Vec::new(),
        }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(counts.added, 1);
}

fn cardigann_body(url: &str) -> Value {
    json!({
        "name": "Tracker",
        "kind": "cardigann",
        "url": url,
        "definitionId": "tracker",
        "settings": {
            "username": "alice",
            "password": "s3cr3t-pass",
            "apikey": "s3cr3t-key"
        }
    })
}

#[tokio::test]
async fn cardigann_create_stores_secret_settings_encrypted_and_returns_only_public_ones() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;
    let mut body = cardigann_body("https://old.tracker.test/");
    body["settings"]["sort"] = json!("seeded");
    body["settings"]["freeleech"] = json!("true");
    body["settings"]["note"] = json!("quirky");
    body["settings"]["token_mode"] = json!("strong");
    body["settings"]["secret_flag"] = json!("true");
    let (status, reply) = app.owner(Method::POST, PATH, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["kind"], "cardigann");
    assert_eq!(reply["definitionId"], "tracker");
    assert_eq!(reply["url"], "https://new.tracker.test/");
    assert_eq!(reply["hasApiKey"], false);
    assert_eq!(reply["apiKeyMustBeReentered"], false);
    assert_eq!(
        reply["settings"],
        json!({
            "username": "alice",
            "sort": "seeded",
            "freeleech": "true",
            "note": "quirky"
        })
    );
    let text = reply.to_string();
    assert!(!text.contains("s3cr3t-pass"), "{text}");
    assert!(!text.contains("s3cr3t-key"), "{text}");
    assert!(!text.contains("password\""), "{text}");

    let id = reply["id"].as_i64().unwrap() as i32;
    let stored = db::indexers::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings["username"], "alice");
    let password = stored.settings["password"].as_str().unwrap();
    let apikey = stored.settings["apikey"].as_str().unwrap();
    let token_mode = stored.settings["token_mode"].as_str().unwrap();
    let secret_flag = stored.settings["secret_flag"].as_str().unwrap();
    assert!(db::secret::is_ciphertext(password));
    assert!(db::secret::is_ciphertext(apikey));
    assert!(db::secret::is_ciphertext(token_mode));
    assert!(db::secret::is_ciphertext(secret_flag));
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, password)
            .unwrap()
            .expose(),
        "s3cr3t-pass"
    );
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, apikey)
            .unwrap()
            .expose(),
        "s3cr3t-key"
    );
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, token_mode)
            .unwrap()
            .expose(),
        "strong"
    );
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, secret_flag)
            .unwrap()
            .expose(),
        "true"
    );
    let debug = format!("{stored:?}");
    assert!(!debug.contains("s3cr3t-pass"), "{debug}");
    assert!(!debug.contains("s3cr3t-key"), "{debug}");
    assert!(debug.contains(db::secret::REDACTED), "{debug}");

    let (status, one) = app.owner(Method::GET, &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["settings"], reply["settings"]);
    let (_, list) = app.owner(Method::GET, PATH, None).await;
    let (_, audit) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    for text in [one.to_string(), list.to_string(), audit.to_string()] {
        assert!(!text.contains("s3cr3t-pass"), "{text}");
        assert!(!text.contains("s3cr3t-key"), "{text}");
    }
}

#[tokio::test]
async fn cardigann_settings_are_validated_against_the_definition() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;

    let valid = cardigann_body("https://new.tracker.test/");
    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut missing = valid.clone();
    missing["settings"]
        .as_object_mut()
        .unwrap()
        .remove("username");
    cases.push(("settings.username", missing));
    let mut missing = valid.clone();
    missing["settings"]
        .as_object_mut()
        .unwrap()
        .remove("password");
    cases.push(("settings.password", missing));
    let mut missing = valid.clone();
    missing["settings"]
        .as_object_mut()
        .unwrap()
        .remove("apikey");
    cases.push(("settings.apikey", missing));
    let mut empty = valid.clone();
    empty["settings"]["username"] = json!("  ");
    cases.push(("settings.username", empty));
    let mut unknown = valid.clone();
    unknown["settings"]["bogus"] = json!("x");
    cases.push(("settings.bogus", unknown));
    let mut info = valid.clone();
    info["settings"]["hint"] = json!("x");
    cases.push(("settings.hint", info));
    let mut bad_select = valid.clone();
    bad_select["settings"]["sort"] = json!("nope");
    cases.push(("settings.sort", bad_select));
    let mut bad_checkbox = valid.clone();
    bad_checkbox["settings"]["freeleech"] = json!("maybe");
    cases.push(("settings.freeleech", bad_checkbox));
    let mut bad_secret_select = valid.clone();
    bad_secret_select["settings"]["token_mode"] = json!("nope");
    cases.push(("settings.token_mode", bad_secret_select));
    let mut bad_secret_checkbox = valid.clone();
    bad_secret_checkbox["settings"]["secret_flag"] = json!("maybe");
    cases.push(("settings.secret_flag", bad_secret_checkbox));
    let mut no_definition = valid.clone();
    no_definition
        .as_object_mut()
        .unwrap()
        .remove("definitionId");
    cases.push(("definitionId", no_definition));
    let mut unknown_definition = valid.clone();
    unknown_definition["definitionId"] = json!("missing");
    cases.push(("definitionId", unknown_definition));
    let mut with_api_key = valid.clone();
    with_api_key["apiKey"] = json!("not-used");
    cases.push(("apiKey", with_api_key));

    for (field, request) in cases {
        let (status, reply) = app.owner(Method::POST, PATH, Some(request.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field, "{field}: {reply}");
        let text = reply.to_string();
        assert!(!text.contains("s3cr3t-pass"), "{text}");
        assert!(!text.contains("s3cr3t-key"), "{text}");
    }

    let (_, list) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(list.as_array().unwrap().len(), 0, "{list}");
}

#[tokio::test]
async fn cardigann_update_keeps_omitted_secrets_and_audits_no_secret_value() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(cardigann_body("https://new.tracker.test/")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");
    let stored_before = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    let password_before = stored_before.settings["password"]
        .as_str()
        .unwrap()
        .to_owned();
    let apikey_before = stored_before.settings["apikey"]
        .as_str()
        .unwrap()
        .to_owned();

    // A rename keeps every stored setting and its ciphertext.
    let (status, renamed) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": "Renamed" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["name"], "Renamed");
    assert_eq!(renamed["settings"], created["settings"]);
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings, stored_before.settings);

    // Omitting secrets keeps them; changing one replaces only that ciphertext.
    let (status, updated) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "settings": { "username": "bob", "password": "new-secret-pass", "apikey": "" }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["settings"], json!({ "username": "bob" }));
    let text = updated.to_string();
    assert!(!text.contains("new-secret-pass"), "{text}");
    assert!(!text.contains("s3cr3t-pass"), "{text}");
    assert!(!text.contains("s3cr3t-key"), "{text}");

    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings["username"], "bob");
    let password_after = stored.settings["password"].as_str().unwrap();
    let apikey_after = stored.settings["apikey"].as_str().unwrap();
    assert_ne!(password_after, password_before);
    assert_eq!(apikey_after, apikey_before);
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, password_after)
            .unwrap()
            .expose(),
        "new-secret-pass"
    );
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, apikey_after)
            .unwrap()
            .expose(),
        "s3cr3t-key"
    );

    let (_, audit) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    let text = audit.to_string();
    for secret in ["new-secret-pass", "s3cr3t-pass", "s3cr3t-key"] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(text.contains("secretSettings"), "{text}");

    // A missing required non-secret field refuses the change and keeps the row.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "settings": { "password": "another-secret" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "settings.username");
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings["password"], password_after);

    // A legacy base URL moves to the definition's current link.
    let (status, moved) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "url": "https://old.tracker.test/" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["url"], "https://new.tracker.test/");
    assert_eq!(moved["settings"], json!({ "username": "bob" }));
}

#[tokio::test]
async fn cardigann_test_validates_settings_and_uses_decrypted_secrets() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("key", "s3cr3t-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<table></table>"))
        .expect(1)
        .mount(&server)
        .await;
    add_definition(&app, "tracker", &cardigann_yaml(&server.uri())).await;
    let (status, created) = app
        .owner(Method::POST, PATH, Some(cardigann_body(&server.uri())))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["movieSearch"], false);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!reply.to_string().contains("s3cr3t-key"));

    // Stored settings that no longer satisfy the definition answer 422 and
    // send no request.
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    let mut settings = stored.settings.as_object().unwrap().clone();
    settings.remove("password");
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.settings = Set(Value::Object(settings));
    active.update(&app.state.db).await.unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "settings.password");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);

    // A secret that cannot be decrypted names the field, never the value.
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    let mut settings = stored.settings.as_object().unwrap().clone();
    let other = db::secret::SecretKey::derive("another root secret");
    settings.insert(
        "password".to_owned(),
        Value::String(db::secret::encrypt(
            &other,
            &db::secret::Secret::new("other"),
        )),
    );
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.settings = Set(Value::Object(settings));
    active.update(&app.state.db).await.unwrap();
    let (status, reply) = app
        .owner(Method::POST, &format!("{PATH}/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "indexer_settings_unreadable");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("settings.password")
            || reply["detail"].as_str().unwrap().contains("password"),
        "{reply}"
    );
    assert!(!reply.to_string().contains("other"));
}

#[tokio::test]
async fn cardigann_definition_switch_validates_and_keeps_public_settings() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;
    let second = cardigann_yaml("https://second.tracker.test/")
        .replace("id: tracker", "id: second")
        .replace("name: Tracker", "name: Second Tracker");
    add_definition(&app, "second", &second).await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(cardigann_body("https://new.tracker.test/")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "definitionId": "second" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "settings.username");

    let (status, switched) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "definitionId": "second",
                "url": "https://second.tracker.test/",
                "settings": {
                    "username": "carol",
                    "password": "second-pass",
                    "apikey": "second-key"
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{switched}");
    assert_eq!(switched["definitionId"], "second");
    assert_eq!(switched["url"], "https://second.tracker.test/");
    assert_eq!(switched["settings"], json!({ "username": "carol" }));
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.definition_id.as_deref(), Some("second"));
    assert_eq!(
        db::secret::decrypt(
            &app.state.secrets,
            stored.settings["password"].as_str().unwrap()
        )
        .unwrap()
        .expose(),
        "second-pass"
    );
}

#[tokio::test]
async fn bulk_edit_changes_a_cardigann_indexer_and_keeps_its_settings() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(cardigann_body("https://new.tracker.test/")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let stored_before = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    let tag = db::entities::tags::ActiveModel {
        label: Set("books".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PATH}/bulk-edit"),
            Some(json!({
                "ids": [id],
                "priority": 7,
                "enabled": false,
                "tags": [tag.id]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["priority"], 7, "{reply}");
    assert_eq!(reply[0]["enabled"], false, "{reply}");
    assert_eq!(reply[0]["tags"], json!([tag.id]), "{reply}");
    assert_eq!(reply[0]["definitionId"], "tracker", "{reply}");
    assert_eq!(
        reply[0]["settings"],
        json!({ "username": "alice" }),
        "{reply}"
    );
    let stored_after = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored_after.settings, stored_before.settings);
    assert_eq!(stored_after.definition_id, stored_before.definition_id);
    assert_eq!(stored_after.url, stored_before.url);
}

#[tokio::test]
async fn metadata_only_cardigann_patches_work_when_the_definition_is_unreadable() {
    let app = App::new().await;
    add_definition(
        &app,
        "tracker",
        &cardigann_yaml("https://new.tracker.test/"),
    )
    .await;
    let (status, created) = app
        .owner(
            Method::POST,
            PATH,
            Some(cardigann_body("https://new.tracker.test/")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");
    let stored_before = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;

    let row = db::entities::definitions::Entity::find_by_id("tracker".to_owned())
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut broken: db::entities::definitions::ActiveModel = row.into();
    broken.content = Set("not: [valid".into());
    broken.update(&app.state.db).await.unwrap();

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "name": "Renamed", "enabled": false, "priority": 9 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Renamed");
    assert_eq!(reply["enabled"], false);
    assert_eq!(reply["priority"], 9);
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings, stored_before.settings);
    assert_eq!(stored.definition_id, stored_before.definition_id);
    assert_eq!(stored.url, stored_before.url);

    db::entities::definitions::Entity::delete_by_id("tracker".to_owned())
        .exec(&app.state.db)
        .await
        .unwrap();
    let tag = db::entities::tags::ActiveModel {
        label: Set("later".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "name": "Renamed Again", "tags": [tag.id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Renamed Again");
    assert_eq!(reply["tags"], json!([tag.id]));
    let stored = db::indexers::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.settings, stored_before.settings);
    assert_eq!(stored.definition_id, stored_before.definition_id);

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "settings": { "username": "alice" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "definitionId");
}
