//! Free-text search across indexers and its grabs (issue #730).

use std::collections::HashMap;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{
    audit_log, downloads, quality_profiles, role_permissions, roles, root_folders, user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::search::{CachedRelease, CachedTarget, SearchCache};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const CLIENT_CATEGORY: &str = "unseenarr";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.search_cache = SearchCache::new();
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
        let (status, cookie, _, bytes) = self.raw(method, path, cookie, body).await;
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn raw(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, HeaderMap, Vec<u8>) {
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
        let headers = response.headers().clone();
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, cookie, headers, bytes.to_vec())
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(&self.owner), body).await;
        (status, body)
    }

    async fn add_indexer(&self, payload: Value) -> i64 {
        let (status, reply) = self
            .owner(Method::POST, "/api/v1/indexers", Some(payload))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap()
    }

    async fn add_client(&self, server: &MockServer) -> i64 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/download-clients",
                Some(json!({
                    "name": "Local",
                    "url": server.uri(),
                    "password": "good",
                    "category": CLIENT_CATEGORY,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap()
    }

    /// A user with a new role holding `permissions`. Returns the cookie.
    async fn member(&self, email: &str, permissions: &[&str]) -> String {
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
            user_id: Set(user_id),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        cookie.unwrap()
    }

    async fn seed_movie(&self) -> (i32, i32) {
        let folder = root_folders::ActiveModel {
            path: Set("/movies-search-test".into()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::create(
            &self.state.db,
            db::movies::NewMovie {
                metadata: db::movies::Metadata {
                    tmdb_id: 603,
                    imdb_id: Some("tt0133093".into()),
                    title: "The Matrix".into(),
                    original_title: None,
                    original_language: None,
                    sort_title: "matrix".into(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        (movie.model.id, movie.profiles[0].id)
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

fn torznab_feed(title: &str, guid: &str, url: &str, magnet: Option<&str>) -> String {
    let magnet = magnet
        .map(|magnet| format!("      <torznab:attr name=\"magneturl\" value=\"{magnet}\" />\n"))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <size>10737418240</size>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <enclosure url="{url}" length="10737418240" type="application/x-bittorrent" />
{magnet}      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="45" />
      <torznab:attr name="category" value="2000" />
    </item>
  </channel>
</rss>
"#
    )
}

fn sse_events(bytes: &[u8]) -> Vec<(String, Value)> {
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    text.split("\n\n")
        .filter_map(|block| {
            let mut name = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    name = Some(value.trim().to_owned());
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push_str(value.trim_start());
                }
            }
            name.map(|name| {
                let value: Value = serde_json::from_str(&data).expect("valid SSE JSON");
                (name, value)
            })
        })
        .collect()
}

fn standalone_release(title: &str) -> CachedRelease {
    CachedRelease {
        target: CachedTarget::Standalone,
        indexer_id: 9999,
        indexer_name: "Alpha".into(),
        guid: format!("guid:{title}"),
        title: title.into(),
        indexer_flags: Vec::new(),
        download_url: Some("http://tracker.test/dl?apikey=secret-download-key".into()),
        magnet_url: Some(format!("magnet:?xt=urn:btih:{HASH}&dn={title}")),
        info_hash: Some(HASH.into()),
        size: Some(1_000_000_000),
        quality_id: 0,
        custom_format_score: 0,
        protocol: "torrent".into(),
        accepted: true,
        group: Vec::new(),
    }
}

async fn mount_qbittorrent(server: &MockServer, add_category: &str, adds: u64) {
    let category = add_category.to_owned();
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CLIENT_CATEGORY: { "name": CLIENT_CATEGORY, "savePath": "/downloads" },
            "unseenarr-search": { "name": "unseenarr-search", "savePath": "/downloads" },
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", add_category))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(format!("category={category}")))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(adds)
        .mount(server)
        .await;
    if add_category == "unseenarr-search" {
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .and(body_string_contains("category=unseenarr&"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn free_text_search_streams_results_and_errors_without_download_urls() {
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;

    let alpha = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&alpha)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .and(query_param("q", "matrix"))
        .and(query_param("cat", "2000"))
        .respond_with(xml(&torznab_feed(
            "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            "alpha-free",
            "http://alpha.test/dl/secret?apikey=secret-alpha-key",
            Some("magnet:?xt=urn:btih:1111111111111111111111111111111111111111"),
        )))
        .expect(1)
        .mount(&alpha)
        .await;
    let beta = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&beta)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&beta)
        .await;
    let disabled = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(JACKETT_CAPS))
        .expect(0)
        .mount(&disabled)
        .await;

    let alpha_id = app
        .add_indexer(json!({
            "name": "Alpha",
            "url": alpha.uri(),
            "apiKey": "secret-alpha-key",
            "categories": [2000],
        }))
        .await;
    let beta_id = app
        .add_indexer(json!({
            "name": "Beta",
            "url": beta.uri(),
            "apiKey": "secret-beta-key",
            "categories": [2000],
        }))
        .await;
    app.add_indexer(json!({
        "name": "Disabled",
        "url": disabled.uri(),
        "apiKey": "secret-disabled-key",
        "enabled": false,
    }))
    .await;

    let (status, _, headers, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search?query=matrix&categories=2000",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(content_type.contains("text/event-stream"), "{content_type}");
    let body = String::from_utf8_lossy(&bytes);
    assert!(!body.contains("secret-alpha-key"), "{body}");
    assert!(!body.contains("secret-beta-key"), "{body}");
    assert!(!body.contains("alpha.test/dl"), "{body}");
    assert!(!body.contains("magnet:"), "{body}");

    let events = sse_events(&bytes);
    let mut by_indexer = HashMap::new();
    let mut done = None;
    for (name, value) in events {
        match name.as_str() {
            "indexer" => {
                by_indexer.insert(value["indexerName"].as_str().unwrap().to_owned(), value);
            }
            "done" => done = Some(value),
            other => panic!("unexpected event {other}"),
        }
    }
    assert_eq!(by_indexer.len(), 2, "one event per answering indexer");
    assert_eq!(done.unwrap()["indexers"], 2);

    let alpha_event = &by_indexer["Alpha"];
    assert_eq!(alpha_event["indexerId"], alpha_id);
    assert!(alpha_event["error"].is_null(), "{alpha_event}");
    let releases = alpha_event["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{alpha_event}");
    let release = &releases[0];
    assert_eq!(release["title"], "The.Matrix.1999.1080p.BluRay.x264-ALPHA");
    assert_eq!(release["size"], 10_737_418_240_u64);
    assert_eq!(release["seeders"], 42);
    assert_eq!(release["leechers"], 3);
    assert_eq!(release["protocol"], "torrent");
    assert_eq!(release["categories"], json!([2000]));
    assert!(release["ageHours"].as_f64().is_some());
    assert!(release["downloadUrl"].is_null() && release["magnetUrl"].is_null());
    assert_eq!(
        release["libraryMatches"][0],
        json!({ "kind": "movie", "id": movie_id, "title": "The Matrix", "year": 1999 })
    );

    let cached = app
        .state
        .search_cache
        .get(release["id"].as_str().unwrap())
        .expect("the result is cached for grab");
    assert_eq!(cached.target, CachedTarget::Standalone);
    assert_eq!(
        cached.download_url.as_deref(),
        Some("http://alpha.test/dl/secret?apikey=secret-alpha-key")
    );

    let beta_event = &by_indexer["Beta"];
    assert_eq!(beta_event["indexerId"], beta_id);
    assert_eq!(beta_event["releases"], json!([]));
    assert_eq!(beta_event["error"]["indexerId"], beta_id);
    assert!(
        beta_event["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "{beta_event}"
    );

    let (status, options) = app
        .owner(Method::GET, "/api/v1/releases/search/options", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let names: Vec<&str> = options["indexers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|indexer| indexer["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Alpha", "Beta"]);
    assert!(
        options["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|category| category["id"] == 2000)
    );
    alpha.verify().await;
    beta.verify().await;
    disabled.verify().await;
}

#[tokio::test]
async fn free_text_search_honours_query_limits_and_counts_limit_use() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .respond_with(xml(&torznab_feed(
            "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            "alpha-free",
            "http://alpha.test/dl/secret?apikey=secret-alpha-key",
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;
    let id = app
        .add_indexer(json!({
            "name": "Alpha",
            "url": server.uri(),
            "apiKey": "secret-alpha-key",
            "categories": [2000],
            "queryLimit": 1,
            "queryLimitPeriod": "hour",
        }))
        .await;

    let (status, _, _, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search?query=matrix",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&bytes);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].1["error"].is_null(), "{events:?}");
    assert_eq!(events[0].1["releases"].as_array().unwrap().len(), 1);

    let (status, _, _, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search?query=matrix",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&bytes);
    let error = &events[0].1["error"];
    assert_eq!(error["indexerId"], id, "{events:?}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("Query limit reached")),
        "{events:?}"
    );
    assert!(error["availableAgain"].is_string(), "{events:?}");

    let (status, statistics) = app
        .owner(Method::GET, "/api/v1/indexers/statistics", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{statistics}");
    let row = &statistics["indexers"][0];
    assert_eq!(row["currentHour"]["queries"], 1, "{statistics}");
    assert_eq!(row["currentDay"]["queries"], 1, "{statistics}");
    let (status, history) = app
        .owner(Method::GET, "/api/v1/indexers/history", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert!(history["total"].as_u64().unwrap() >= 1, "{history}");
    server.verify().await;
}

#[tokio::test]
async fn free_text_search_applies_the_indexer_minimum_seeders() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .respond_with(xml(&torznab_feed(
            "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            "alpha-free",
            "http://alpha.test/dl/secret?apikey=secret-alpha-key",
            None,
        )))
        .mount(&server)
        .await;
    app.add_indexer(json!({
        "name": "Alpha",
        "url": server.uri(),
        "apiKey": "secret-alpha-key",
        "categories": [2000],
        "minimumSeeders": 100,
    }))
    .await;

    let (status, _, _, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search?query=matrix",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&bytes);
    assert!(events[0].1["error"].is_null(), "{events:?}");
    assert_eq!(events[0].1["releases"], json!([]), "{events:?}");
}

#[tokio::test]
async fn search_validates_query_and_indexer_filter_and_requires_search_run() {
    let app = App::new().await;
    for path in [
        "/api/v1/releases/search?query=",
        "/api/v1/releases/search?query=matrix&indexerIds=999",
        "/api/v1/releases/search?query=matrix&categories=abc",
    ] {
        let (status, _, _, bytes) = app.raw(Method::GET, path, Some(&app.owner), None).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{path}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    let cookie = app.member("reader@example.com", &["release:grab"]).await;
    let (status, _, _, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search?query=matrix",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let (status, _, _, bytes) = app
        .raw(
            Method::GET,
            "/api/v1/releases/search/options",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[tokio::test]
async fn standalone_grab_needs_queue_manage_uses_its_own_category_and_is_audited() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, "unseenarr-search", 1).await;
    app.add_client(&server).await;
    app.state
        .search_cache
        .insert("free1".into(), standalone_release("Some.Album.2024.FLAC"));
    let cookie = app
        .member("grabber@example.com", &["search:run", "release:grab"])
        .await;
    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/v1/releases/grab",
            Some(&cookie),
            Some(json!({ "id": "free1" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "queue:manage", "{reply}");
    assert!(app.state.search_cache.get("free1").is_some());

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "free1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    assert!(grabbed.get("downloadId").is_none(), "{grabbed}");
    assert_eq!(grabbed["clientDownloadId"], HASH);
    assert!(app.state.search_cache.get("free1").is_none());
    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );

    let audits = audit_log::Entity::find().all(&app.state.db).await.unwrap();
    let grab_audit = audits
        .iter()
        .find(|row| row.action == "release.grabbed")
        .expect("the grab is audited");
    assert_eq!(grab_audit.target_kind.as_deref(), Some("indexer"));
    let data = grab_audit.data.clone().unwrap_or(Value::Null);
    assert_eq!(data["standalone"], true);
    assert_eq!(data["releaseTitle"], "Some.Album.2024.FLAC");
    assert_eq!(data["clientDownloadId"], HASH);
    assert!(!data.to_string().contains("secret-download-key"));
    assert!(!data.to_string().contains("magnet:"));
    server.verify().await;
}

#[tokio::test]
async fn standalone_grab_respects_the_indexer_grab_limit() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, "unseenarr-search", 1).await;
    app.add_client(&server).await;
    let indexer_id = app
        .add_indexer(json!({
            "name": "Alpha",
            "url": "http://alpha.test/api",
            "apiKey": "alpha-key",
            "grabLimit": 1,
            "grabLimitPeriod": "hour",
        }))
        .await;
    for id in ["free1", "free2"] {
        let mut release = standalone_release("Some.Album.2024.FLAC");
        release.indexer_id = i32::try_from(indexer_id).unwrap();
        app.state.search_cache.insert(id.into(), release);
    }

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "free1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");

    let (status, refused) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "free2" })),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
    assert_eq!(refused["code"], "indexer_grab_limit", "{refused}");
    assert!(
        refused["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("Grab limit reached")),
        "{refused}"
    );
    assert!(app.state.search_cache.get("free2").is_some());
    let (status, statistics) = app
        .owner(Method::GET, "/api/v1/indexers/statistics", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{statistics}");
    assert_eq!(statistics["indexers"][0]["currentHour"]["grabs"], 1);
    server.verify().await;
}

#[tokio::test]
async fn a_free_text_result_matched_to_a_movie_grabs_through_the_normal_path() {
    let app = App::new().await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, CLIENT_CATEGORY, 1).await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "free-movie".into(),
        standalone_release("The.Matrix.1999.1080p.BluRay.x264-ALPHA"),
    );

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "free-movie", "movieId": movie_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("matched grab creates a download row");
    assert_eq!(download.movie_id, Some(movie_id));
    assert_eq!(download.movie_profile_id, Some(movie_profile_id));
    assert_eq!(download.state, "queued");
    assert_eq!(download.client_download_id, HASH);
    assert!(app.state.search_cache.get("free-movie").is_none());

    let audits = audit_log::Entity::find().all(&app.state.db).await.unwrap();
    let grab_audit = audits
        .iter()
        .find(|row| row.action == "release.grabbed")
        .expect("the grab is audited");
    assert_eq!(grab_audit.target_kind.as_deref(), Some("download"));
    assert_eq!(grab_audit.target_id, Some(download_id.to_string()));
    let data = grab_audit.data.clone().unwrap_or(Value::Null);
    assert_eq!(data["standalone"], false);
    assert_eq!(data["movieId"], movie_id);
    server.verify().await;
}
