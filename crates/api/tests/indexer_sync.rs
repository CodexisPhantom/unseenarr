//! Indexer sync to Sonarr, Radarr, Lidarr, Readarr and Whisparr (issue #733).

use std::sync::{Arc, Mutex};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{any, method, path, query_param};
use wiremock::{Mock, MockServer, Request as WireRequest, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const APP_KEY: &str = "app-api-key-secret";
const PROWLARR_CAPS: &str = include_str!("../../../fixtures/torznab/prowlarr_caps_no_imdb.xml");
const PROWLARR_INDEXERS: &str = include_str!("../../../fixtures/prowlarr/indexer.json");

fn fixture(kind: &str) -> Value {
    let text = match kind {
        "radarr" => include_str!("../../../fixtures/indexer_sync/radarr.json"),
        "sonarr" => include_str!("../../../fixtures/indexer_sync/sonarr.json"),
        "lidarr" => include_str!("../../../fixtures/indexer_sync/lidarr.json"),
        "readarr" => include_str!("../../../fixtures/indexer_sync/readarr.json"),
        "whisparr" => include_str!("../../../fixtures/indexer_sync/whisparr.json"),
        _ => panic!("unknown fixture {kind}"),
    };
    serde_json::from_str(text).unwrap()
}

/// A fake companion app backed by its recorded indexer list. Mutations echo
/// the request back with a stable id, as the real indexer endpoints do.
struct FakeApp {
    kind: String,
    items: Vec<Value>,
    next_id: i32,
    requests: Vec<(String, String, Option<Value>)>,
    offline: Option<u16>,
}

impl FakeApp {
    fn new(kind: &str, items: Vec<Value>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            kind: kind.to_owned(),
            next_id: 100,
            items,
            requests: Vec::new(),
            offline: None,
        }))
    }

    fn set_offline(&mut self, status: u16) {
        self.offline = Some(status);
    }

    fn respond(&mut self, request: &WireRequest) -> ResponseTemplate {
        let method = request.method.as_str().to_owned();
        let path = request.url.path().to_owned();
        let body = serde_json::from_slice::<Value>(&request.body).ok();
        self.requests
            .push((method.clone(), path.clone(), body.clone()));
        if let Some(status) = self.offline {
            return ResponseTemplate::new(status).set_body_string("offline");
        }
        let version = match self.kind.as_str() {
            "lidarr" | "readarr" => "v1",
            _ => "v3",
        };
        let base = format!("/api/{version}/indexer");
        if path != base && !path.starts_with(&format!("{base}/")) {
            return ResponseTemplate::new(404).set_body_string("not found");
        }
        match method.as_str() {
            "GET" if path == base => {
                ResponseTemplate::new(200).set_body_json(Value::Array(self.items.clone()))
            }
            "POST" if path == base => {
                let mut resource = body.unwrap_or_else(|| json!({}));
                let id = self.next_id;
                self.next_id += 1;
                resource["id"] = json!(id);
                self.items.push(resource.clone());
                ResponseTemplate::new(201).set_body_json(resource)
            }
            "PUT" | "DELETE" => {
                let id: i32 = path
                    .strip_prefix(&format!("{base}/"))
                    .and_then(|rest| rest.parse().ok())
                    .unwrap_or(0);
                let Some(position) = self.items.iter().position(|item| item["id"] == json!(id))
                else {
                    return ResponseTemplate::new(404).set_body_string("not found");
                };
                if method == "DELETE" {
                    self.items.remove(position);
                    return ResponseTemplate::new(200).set_body_json(json!({}));
                }
                let mut resource = body.unwrap_or_else(|| json!({}));
                resource["id"] = json!(id);
                self.items[position] = resource.clone();
                ResponseTemplate::new(202).set_body_json(resource)
            }
            _ => ResponseTemplate::new(404).set_body_string("not found"),
        }
    }

    fn writes(&self) -> Vec<(String, String, Option<Value>)> {
        self.requests
            .iter()
            .filter(|(method, _, _)| method != "GET")
            .cloned()
            .collect()
    }
}

async fn mount_fake(server: &MockServer, fake: Arc<Mutex<FakeApp>>) {
    let state = fake;
    Mock::given(any())
        .respond_with(move |request: &WireRequest| state.lock().unwrap().respond(request))
        .mount(server)
        .await;
}

struct App {
    router: Router,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let mut app = Self {
            router: router(state.clone()),
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send_session(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send_session(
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
        let (status, _, reply) = self
            .send_session(method, path, Some(&self.owner), body)
            .await;
        (status, reply)
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/users",
                Some(json!({
                    "name": "Member",
                    "email": email,
                    "password": PASSWORD,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        let id = reply["id"].as_str().unwrap().to_owned();
        let (status, reply) = self
            .owner(
                Method::PUT,
                &format!("/api/v1/users/{id}/permissions"),
                Some(json!({ "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let (status, cookie, reply) = self
            .send_session(
                Method::POST,
                "/api/auth/sign-in/email",
                None,
                Some(json!({ "email": email, "password": PASSWORD })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        cookie.unwrap()
    }

    async fn add_indexer(&self, name: &str, kind: &str, url: &str, categories: Value) -> i32 {
        self.add_indexer_with(name, kind, url, categories, json!([]), json!([]))
            .await
    }

    async fn add_indexer_with(
        &self,
        name: &str,
        kind: &str,
        url: &str,
        categories: Value,
        tv_categories: Value,
        tags: Value,
    ) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": name,
                    "kind": kind,
                    "url": url,
                    "apiKey": "upstream-key",
                    "categories": categories,
                    "tvCategories": tv_categories,
                    "tags": tags,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn create_app(&self, body: Value) -> Value {
        let (status, reply) = self
            .owner(Method::POST, "/api/v1/indexer-apps", Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply
    }

    async fn get(
        &self,
        path: &str,
        header_key: Option<&str>,
        ua: Option<&str>,
    ) -> (StatusCode, String) {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(key) = header_key {
            request = request.header("X-Api-Key", key);
        }
        if let Some(ua) = ua {
            request = request.header(header::USER_AGENT, ua);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let _ = headers;
        (status, text)
    }
}

fn app_body(kind: &str, name: &str, url: &str, sync_level: &str) -> Value {
    json!({
        "kind": kind,
        "name": name,
        "url": url,
        "apiKey": APP_KEY,
        "categories": kind_categories(kind),
        "syncLevel": sync_level,
    })
}

fn kind_categories(kind: &str) -> Value {
    match kind {
        "sonarr" => json!([5000, 5040]),
        "radarr" => json!([2000, 2040]),
        "lidarr" => json!([3000, 3040]),
        "readarr" => json!([7000, 7040]),
        "whisparr" => json!([6000, 6040]),
        _ => panic!("unknown kind"),
    }
}

#[tokio::test]
async fn app_entries_need_indexers_manage_and_never_return_a_key() {
    let app = App::new().await;
    let cookie = app.member("reader@example.com", &["indexers:read"]).await;
    let (status, _, reply) = app
        .send_session(Method::GET, "/api/v1/indexer-apps", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "indexers:manage");
    let (status, _, reply) = app
        .send_session(
            Method::GET,
            "/api/v1/settings/indexer-sync",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");

    let manager = app
        .member("manager@example.com", &["indexers:manage"])
        .await;
    let body = app_body("radarr", "Radarr", "http://radarr.example:7878", "off");
    let (status, _, reply) = app
        .send_session(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(&manager),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["apiKeyMustBeReentered"], false);
    assert_eq!(reply["feedKeyMustBeReentered"], false);
    let text = reply.to_string();
    assert!(!text.contains(APP_KEY), "{text}");
    assert!(reply.get("apiKey").is_none(), "{text}");
    assert!(reply.get("feedApiKey").is_none(), "{text}");

    let (status, listed) = app
        .send_session(Method::GET, "/api/v1/indexer-apps", Some(&manager), None)
        .await
        .into_status_reply();
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1);
}

trait IntoStatusReply {
    fn into_status_reply(self) -> (StatusCode, Value);
}

impl IntoStatusReply for (StatusCode, Option<String>, Value) {
    fn into_status_reply(self) -> (StatusCode, Value) {
        (self.0, self.2)
    }
}

#[tokio::test]
async fn app_entry_validation_update_and_delete_revoke_the_feed_key() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(json!({
                "kind": "nope",
                "name": "Bad",
                "url": "http://radarr.example:7878",
                "apiKey": APP_KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "kind");

    let first = app
        .create_app(app_body(
            "radarr",
            "Radarr",
            "http://radarr.example:7878",
            "off",
        ))
        .await;
    let id = first["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(app_body(
                "radarr",
                "Radarr",
                "http://other.example:7878",
                "off",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexer-apps/{id}"),
            Some(json!({ "url": "http://radarr.example:7879" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "apiKey");

    let (status, updated) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexer-apps/{id}"),
            Some(json!({
                "name": "Radarr 4K",
                "url": "http://radarr.example:7879",
                "apiKey": "new-app-key",
                "categories": [2000],
                "syncLevel": "full",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Radarr 4K");
    assert_eq!(updated["url"], "http://radarr.example:7879");
    assert_eq!(updated["syncLevel"], "full");
    assert_eq!(updated["categories"], json!([2000]));

    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/indexer-apps/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, reply) = app.owner(Method::GET, "/api/v1/indexer-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn sync_profile_settings_round_trip_and_clear_minimum_seeders() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/indexer-sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableRss"], true);
    assert_eq!(reply["enableAutomaticSearch"], true);
    assert_eq!(reply["enableInteractiveSearch"], true);
    assert_eq!(reply["minimumSeeders"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({
                "enableRss": false,
                "enableAutomaticSearch": false,
                "enableInteractiveSearch": true,
                "minimumSeeders": 7,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableRss"], false);
    assert_eq!(reply["enableAutomaticSearch"], false);
    assert_eq!(reply["minimumSeeders"], 7);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "minimumSeeders": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["minimumSeeders"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "minimumSeeders": -1 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn sync_adds_an_idempotent_feed_preserves_unmanaged_settings_and_removes_it() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let app_entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = app_entry["id"].as_i64().unwrap();

    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    assert_eq!(report["updated"], 0);
    assert_eq!(report["removed"], 0);

    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].0, "POST");
    assert_eq!(writes[0].1, "/api/v3/indexer");
    let created = writes[0].2.clone().unwrap();
    assert_eq!(created["implementation"], "Torznab");
    assert_eq!(created["protocol"], "torrent");
    assert_eq!(created["enableRss"], true);
    assert_eq!(created["enableAutomaticSearch"], true);
    assert_eq!(created["enableInteractiveSearch"], true);
    assert_eq!(created["priority"], 25);
    let fields = created["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("apiPath")["value"], json!("/api"));
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_eq!(field("minimumSeeders")["value"], json!(0));
    let feed_key = field("apiKey")["value"].as_str().unwrap().to_owned();
    assert!(!feed_key.is_empty());
    assert_ne!(feed_key, APP_KEY);

    // The generated feed key really opens the local feed.
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(PROWLARR_CAPS.as_bytes().to_vec(), "application/xml"),
        )
        .mount(&upstream)
        .await;
    app.owner(
        Method::PATCH,
        &format!("/api/v1/indexers/{local_id}"),
        Some(json!({ "url": upstream.uri() })),
    )
    .await;
    let (status, text) = app
        .get(
            &format!("/prowlarr/{local_id}/api?t=caps&apikey={feed_key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("<caps>"), "{text}");

    // The second run changes nothing: only the GET happens.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 0, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // A user changes unmanaged settings in the app. Full sync keeps them and
    // updates only the fields Unseenarr manages.
    {
        let mut fake_app = fake.lock().unwrap();
        let item = &mut fake_app.items[0];
        item["priority"] = json!(45);
        item["downloadClientId"] = json!(3);
        item["tags"] = json!([9]);
        item["userNote"] = json!("keep me");
        for field in item["fields"].as_array_mut().unwrap() {
            if field["name"] == json!("additionalParameters") {
                field["value"] = json!("keep=this");
            }
        }
        item["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "order": 20, "name": "additionalParameters", "label": "Extra", "value": "keep=this", "type": "textbox", "advanced": true, "privacy": "normal", "isFloat": false }));
    }
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "enableInteractiveSearch": false, "minimumSeeders": 12 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    let put = writes.last().unwrap();
    assert_eq!(put.0, "PUT");
    assert_eq!(put.1, "/api/v3/indexer/100");
    let body = put.2.clone().unwrap();
    assert_eq!(body["priority"], 45);
    assert_eq!(body["downloadClientId"], 3);
    assert_eq!(body["tags"], json!([9]));
    assert_eq!(body["userNote"], "keep me");
    assert_eq!(body["enableInteractiveSearch"], false);
    assert_eq!(body["enableRss"], true);
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(field("minimumSeeders")["value"], json!(12));
    assert_eq!(field("additionalParameters")["value"], json!("keep=this"));

    // A second run with the updated answer changes nothing.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // Deleting the local indexer removes the linked feed, and only that feed.
    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    let last = writes.last().unwrap();
    assert_eq!(last.0, "DELETE");
    assert_eq!(last.1, "/api/v3/indexer/100");

    // A further sync has no stale link left to remove.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 0, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // Deleting the app revokes the generated feed key.
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/indexer-apps/{app_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app
        .get(
            &format!("/prowlarr/{local_id}/api?t=caps&apikey={feed_key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_app_never_changes_an_indexer_it_did_not_create() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", fixture("radarr").as_array().unwrap().clone());
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    assert!(
        writes
            .iter()
            .all(|(_, path, _)| path != "/api/v3/indexer/4"),
        "{writes:?}"
    );
    let remote = fake.lock().unwrap().items.clone();
    assert_eq!(
        remote.iter().filter(|item| item["id"] == json!(4)).count(),
        1
    );
    assert_eq!(
        remote.iter().find(|item| item["id"] == json!(4)).unwrap()["name"],
        "Existing Tracker"
    );

    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
    let remote = fake.lock().unwrap().items.clone();
    assert!(remote.iter().any(|item| item["id"] == json!(4)));
    assert!(!remote.iter().any(|item| item["id"] == json!(100)));
}

#[tokio::test]
async fn add_remove_adds_and_removes_but_never_updates() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "add_remove"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");

    app.owner(
        Method::PATCH,
        &format!("/api/v1/indexers/{local_id}"),
        Some(json!({ "name": "Renamed Tracker" })),
    )
    .await;
    app.owner(
        Method::PUT,
        "/api/v1/settings/indexer-sync",
        Some(json!({ "enableRss": false })),
    )
    .await;
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
}

#[tokio::test]
async fn off_level_never_contacts_the_app() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    app.add_indexer(
        "Tracker",
        "torznab",
        "http://tracker.example/api",
        json!([2000]),
    )
    .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "off"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 0);
    assert!(fake.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn an_offline_app_does_not_stop_the_others() {
    let app = App::new().await;
    let working = MockServer::start().await;
    let fake_working = FakeApp::new("radarr", vec![]);
    mount_fake(&working, fake_working.clone()).await;
    let offline = MockServer::start().await;
    let fake_offline = FakeApp::new("sonarr", vec![]);
    fake_offline.lock().unwrap().set_offline(503);
    mount_fake(&offline, fake_offline.clone()).await;

    let _first = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000, 5000]),
        )
        .await;
    let offline_entry = app
        .create_app(app_body("sonarr", "Sonarr", &offline.uri(), "full"))
        .await;
    let working_entry = app
        .create_app(app_body("radarr", "Radarr", &working.uri(), "full"))
        .await;
    let (status, report) = app
        .owner(Method::POST, "/api/v1/indexer-apps/sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let apps = report["apps"].as_array().unwrap();
    let sonarr = apps
        .iter()
        .find(|row| row["appId"] == offline_entry["id"])
        .unwrap();
    assert_eq!(sonarr["ok"], false, "{sonarr}");
    assert!(
        sonarr["error"].as_str().unwrap().contains("HTTP 503"),
        "{sonarr}"
    );
    let radarr = apps
        .iter()
        .find(|row| row["appId"] == working_entry["id"])
        .unwrap();
    assert_eq!(radarr["ok"], true, "{radarr}");
    assert_eq!(radarr["report"]["created"], 1, "{radarr}");
    assert_eq!(fake_working.lock().unwrap().writes().len(), 1);

    let (status, listed) = app.owner(Method::GET, "/api/v1/indexer-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let failed = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == offline_entry["id"])
        .unwrap();
    assert_eq!(failed["lastSyncStatus"], "failed");
    assert!(
        failed["lastSyncError"]
            .as_str()
            .unwrap()
            .contains("HTTP 503")
    );
}

#[tokio::test]
async fn every_app_kind_uses_its_indexer_endpoint_and_recorded_list() {
    for (kind, expected_version, implementation, protocol) in [
        ("radarr", "v3", "Torznab", "torrent"),
        ("sonarr", "v3", "Torznab", "torrent"),
        ("lidarr", "v1", "Torznab", "torrent"),
        ("readarr", "v1", "Torznab", "torrent"),
        ("whisparr", "v3", "Torznab", "torrent"),
    ] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeApp::new(kind, fixture(kind).as_array().unwrap().clone());
        mount_fake(&server, fake.clone()).await;
        let categories = if kind == "sonarr" {
            json!([5000, 5040])
        } else {
            kind_categories(kind)
        };
        let categories_id = categories.as_array().unwrap()[0].as_i64().unwrap() as i32;
        app.add_indexer_with(
            &format!("{kind} tracker"),
            "torznab",
            "http://tracker.example/api",
            json!([categories_id]),
            json!([]),
            json!([]),
        )
        .await;
        let entry = app
            .create_app(app_body(kind, kind, &server.uri(), "full"))
            .await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");
        let requests = fake.lock().unwrap().requests.clone();
        assert_eq!(
            requests[0].1,
            format!("/api/{expected_version}/indexer"),
            "{kind}: {requests:?}"
        );
        let writes = fake.lock().unwrap().writes();
        let post = writes
            .iter()
            .find(|(method, _, _)| method == "POST")
            .unwrap();
        assert_eq!(post.1, format!("/api/{expected_version}/indexer"));
        let body = post.2.clone().unwrap();
        assert_eq!(body["implementation"], implementation, "{kind}");
        assert_eq!(body["protocol"], protocol, "{kind}");
        assert!(
            !writes
                .iter()
                .any(|(_, lead, _)| lead.contains("/indexer/4")),
            "{kind}: {writes:?}"
        );
    }
}

#[tokio::test]
async fn newznab_indexer_becomes_a_newznab_feed_and_tags_filter_indexers() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("sonarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let (status, tag) = app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "Synced" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{tag}");
    let tag_id = tag["id"].as_i64().unwrap();
    let matched = app
        .add_indexer_with(
            "Usenet TV",
            "newznab",
            "http://usenet.example/api",
            json!([5000]),
            json!([]),
            json!([tag_id]),
        )
        .await;
    let _unmatched = app
        .add_indexer(
            "Other",
            "torznab",
            "http://other.example/api",
            json!([5000]),
        )
        .await;
    let mut body = app_body("sonarr", "Sonarr", &server.uri(), "full");
    body["tags"] = json!([tag_id]);
    let entry = app.create_app(body).await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let body = fake.lock().unwrap().writes()[0].2.clone().unwrap();
    assert_eq!(body["implementation"], "Newznab");
    assert_eq!(body["protocol"], "usenet");
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{matched}/"))
    );
    assert_eq!(field("categories")["value"], json!([5000]));
    assert_eq!(field("tvCategories")["value"], json!([5000]));
    // Sonarr's Torznab/Newznab settings do not take apiPath.
    assert!(fields.iter().all(|field| field["name"] != json!("apiPath")));
}

#[tokio::test]
async fn takeover_preview_lists_prowlarr_feeds_and_takeover_links_them() {
    let app = App::new().await;
    // A Prowlarr import source, imported from its recorded answer.
    let prowlarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(PROWLARR_INDEXERS.as_bytes().to_vec(), "application/json"),
        )
        .mount(&prowlarr)
        .await;
    let (status, source) = app
        .owner(
            Method::POST,
            "/api/v1/import-sources",
            Some(json!({
                "kind": "prowlarr",
                "name": "Prowlarr",
                "url": prowlarr.uri(),
                "apiKey": "prowlarr-key",
                "resources": ["indexers"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source_id = source["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/import-sources/{source_id}/run"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["indexers"]["created"], 3, "{report}");
    let local = app.owner(Method::GET, "/api/v1/indexers", None).await.1;
    let local_id = local
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Example Tracker")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // The app has a Prowlarr-created feed and a user feed that must not be
    // listed or changed.
    let raw_base = format!("{}/1/", prowlarr.uri());
    let prowlarr_feed = json!({
        "id": 7,
        "name": "Example Tracker",
        "fields": [
            { "order": 0, "name": "baseUrl", "label": "URL", "value": raw_base, "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 1, "name": "apiPath", "label": "API Path", "value": "/api", "type": "textbox", "advanced": true, "privacy": "normal", "isFloat": false },
            { "order": 2, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false },
            { "order": 3, "name": "categories", "label": "Categories", "value": [2000, 5000], "type": "select", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 4, "name": "minimumSeeders", "label": "Minimum Seeders", "value": 5, "type": "number", "advanced": true, "privacy": "normal", "isFloat": false }
        ],
        "implementationName": "Torznab",
        "implementation": "Torznab",
        "configContract": "TorznabSettings",
        "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
        "tags": [1],
        "enableRss": true,
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": true,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": "torrent",
        "priority": 30,
        "downloadClientId": 0
    });
    let user_feed = json!({
        "id": 8,
        "name": "User Feed",
        "fields": [
            { "order": 0, "name": "baseUrl", "label": "URL", "value": "https://user.example/api", "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 1, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false }
        ],
        "implementationName": "Torznab",
        "implementation": "Torznab",
        "configContract": "TorznabSettings",
        "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
        "tags": [],
        "enableRss": true,
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": true,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": "torrent",
        "priority": 25,
        "downloadClientId": 0
    });
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![prowlarr_feed, user_feed]);
    mount_fake(&server, fake.clone()).await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();

    let (status, preview) = app
        .owner(
            Method::GET,
            &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(fake.lock().unwrap().writes().is_empty());
    let candidates = preview["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{preview}");
    assert_eq!(candidates[0]["appIndexerId"], 7);
    assert_eq!(candidates[0]["localIndexerId"], local_id);
    assert_eq!(candidates[0]["localIndexerName"], "Example Tracker");
    assert_eq!(candidates[0]["canTakeOver"], true);

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [8] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(fake.lock().unwrap().writes().is_empty());

    let (status, taken) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [7] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["takenOver"], 1, "{taken}");
    assert_eq!(taken["names"], json!(["Example Tracker"]));
    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].0, "PUT");
    assert_eq!(writes[0].1, "/api/v3/indexer/7");
    let body = writes[0].2.clone().unwrap();
    assert_eq!(body["priority"], 30);
    assert_eq!(body["tags"], json!([1]));
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_ne!(field("apiKey")["value"], json!("********"));
    // The unlinked user feed was never touched.
    assert!(
        fake.lock()
            .unwrap()
            .items
            .iter()
            .any(|item| item["id"] == json!(8) && item["name"] == "User Feed")
    );

    // A following sync manages the taken-over feed and adds the remaining
    // matching local indexer (Torrent RSS from the Prowlarr fixture).
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before + 1);

    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 2, "{report}");
    assert_eq!(report["created"], 0, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    let writes_after = fake.lock().unwrap().writes();
    assert_eq!(writes_after.len(), writes_before, "{writes_after:?}");
}
