//! Indexer request history (issue #723, docs/04-database.md,
//! docs/05-api.md).

use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, Utc};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set,
};
use db::entities::{
    downloads, quality_profiles, role_permissions, roles, root_folders, user_roles,
};
use db::indexer_history::{Entry, Filter, Kind, Outcome, Source};
use db::settings::Overrides;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::search::{CachedRelease, CachedTarget, SearchCache};
use wiremock::matchers::{
    body_string_contains, method, path, path_regex, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const API_KEY: &str = "history-secret-key-723";
const DOWNLOAD_URL: &str = "http://tracker.example/dl/secret-file.torrent";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const MAGNET: &str = "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333";
const CATEGORY: &str = "unseenarr";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const REJECTED: &str = include_str!("../../../fixtures/torznab/error_credentials.xml");
const PAGED_CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <limits max="2" default="2" />
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="q"/>
  </searching>
  <categories>
    <category id="2000" name="Movies"/>
  </categories>
</caps>"#;

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        Self::with_overrides(Overrides::default()).await
    }

    async fn with_cache(cache: SearchCache) -> Self {
        Self::build(Overrides::default(), cache).await
    }

    async fn with_overrides(overrides: Overrides) -> Self {
        Self::build(overrides, SearchCache::new()).await
    }

    async fn build(overrides: Overrides, cache: SearchCache) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = overrides;
        state.search_cache = cache;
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
            path: Set("/movies".into()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::MediaKind.eq("movie"))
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
                    digital_release: Some("1999-03-31".into()),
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

    async fn add_indexer(&self, server: &MockServer, key: &str) -> i32 {
        self.add_named_indexer(server, key, "Mock").await
    }

    async fn add_named_indexer(&self, server: &MockServer, key: &str, name: &str) -> i32 {
        self.add_indexer_with_priority(server, key, name, 25).await
    }

    async fn add_indexer_with_priority(
        &self,
        server: &MockServer,
        key: &str,
        name: &str,
        priority: i32,
    ) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": name,
                    "url": server.uri(),
                    "apiKey": key,
                    "proxyId": null,
                    "priority": priority,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn add_client(&self, server: &MockServer) {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/download-clients",
                Some(json!({
                    "name": "Local",
                    "url": server.uri(),
                    "password": "good",
                    "category": CATEGORY,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }

    async fn history(&self, query: &str) -> Value {
        let (status, reply) = self
            .owner(
                Method::GET,
                &format!("/api/v1/indexers/history{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    async fn statistics(&self, query: &str) -> Value {
        let (status, reply) = self
            .owner(
                Method::GET,
                &format!("/api/v1/indexers/statistics{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    async fn text(&self, path: &str, cookie: &str) -> (StatusCode, String) {
        let request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

fn feed(title: &str, guid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <enclosure url="{DOWNLOAD_URL}" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="category" value="2040" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="45" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{MAGNET}" />
    </item>
  </channel>
</rss>
"#
    )
}

async fn mount_caps(server: &MockServer, key: &str, caps: &str) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", key))
        .respond_with(xml(caps))
        .mount(server)
        .await;
}

async fn mount_indexer(server: &MockServer, key: &str, feed_body: String) {
    mount_caps(server, key, CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", key))
        .respond_with(xml(&feed_body))
        .mount(server)
        .await;
}

async fn mount_feed(server: &MockServer, key: &str, feed_body: String) {
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("apikey", key))
        .respond_with(xml(&feed_body))
        .mount(server)
        .await;
}

async fn mount_qbittorrent(server: &MockServer, adds: u64) {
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
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(adds)
        .mount(server)
        .await;
}

fn cached_release(
    movie_id: i32,
    movie_profile_id: i32,
    indexer_id: i32,
    title: &str,
) -> CachedRelease {
    CachedRelease {
        target: CachedTarget::Movie {
            movie_id,
            movie_profile_id,
        },
        indexer_id,
        indexer_name: "Mock".into(),
        guid: format!("guid:{title}"),
        title: title.into(),
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
        download_url: Some(DOWNLOAD_URL.into()),
        magnet_url: Some(MAGNET.into()),
        info_hash: Some(HASH.into()),
        size: Some(4_000_000_000),
        quality_id: 7,
        custom_format_score: 0,
        protocol: "torrent".into(),
        accepted: true,
        group: Vec::new(),
    }
}

async fn wait_for_rows(app: &App, expected: u64) -> Vec<db::entities::indexer_history::Model> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (rows, total) =
            db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 100)
                .await
                .unwrap();
        if total >= expected {
            return rows;
        }
        if Instant::now() >= deadline {
            panic!("expected {expected} indexer history rows, got {total}: {rows:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn insert_row(
    app: &App,
    indexer_id: Option<i32>,
    name: &str,
    kind: Kind,
    source: Source,
    outcome: Outcome,
    created_at: &str,
) {
    db::indexer_history::insert(
        &app.state.db,
        Entry {
            indexer_id,
            indexer_name: name.into(),
            kind,
            source,
            result_count: matches!(kind, Kind::Search | Kind::Rss).then_some(2),
            duration_ms: 4,
            outcome,
            created_at: created_at.into(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn search_records_caps_and_search_without_secrets_and_reuses_caps() {
    let server = MockServer::start().await;
    mount_indexer(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    let rows = wait_for_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let caps = rows.iter().find(|row| row.kind == "caps").unwrap();
    assert_eq!(caps.indexer_id, Some(indexer_id));
    assert_eq!(caps.indexer_name, "Mock");
    assert_eq!(caps.source, "interactive");
    assert_eq!(caps.result_count, None);
    assert_eq!(caps.outcome, "ok");
    assert!(caps.duration_ms >= 0);
    assert!(!caps.created_at.is_empty());
    let search = rows.iter().find(|row| row.kind == "search").unwrap();
    assert_eq!(search.indexer_id, Some(indexer_id));
    assert_eq!(search.source, "interactive");
    assert_eq!(search.result_count, Some(1));
    assert_eq!(search.outcome, "ok");

    let page = app.history("").await;
    assert_eq!(page["total"], 2, "{page}");
    assert_eq!(page["page"], 1);
    assert_eq!(page["pageSize"], 50);
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "search")
        .unwrap();
    assert_eq!(item["indexerId"], indexer_id);
    assert_eq!(item["indexerName"], "Mock");
    assert_eq!(item["source"], "interactive");
    assert_eq!(item["resultCount"], 1);
    assert_eq!(item["outcome"], "ok");
    assert!(item["durationMs"].is_i64() || item["durationMs"].is_u64());
    assert!(item["createdAt"].is_string());

    let text = page.to_string();
    assert!(!text.contains(API_KEY), "{text}");
    assert!(!text.contains(DOWNLOAD_URL), "{text}");
    assert!(!text.contains("magnet:"), "{text}");
    assert!(!text.contains(&server.uri()), "{text}");
    for row in &rows {
        let stored = format!("{row:?}");
        assert!(!stored.contains(API_KEY), "{stored}");
        assert!(!stored.contains(DOWNLOAD_URL), "{stored}");
        assert!(!stored.contains("magnet:"), "{stored}");
    }

    // The second search reuses the cached caps: only a new search row.
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = wait_for_rows(&app, 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.kind == "caps").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.kind == "search").count(), 2);
}

#[tokio::test]
async fn failed_search_is_recorded_without_failing_the_search() {
    let server = MockServer::start().await;
    mount_caps(&server, API_KEY, CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", API_KEY))
        .respond_with(ResponseTemplate::new(500).set_body_string("busy"))
        .mount(&server)
        .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"].as_array().unwrap().len(), 1);
    let rows = wait_for_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let caps = rows.iter().find(|row| row.kind == "caps").unwrap();
    assert_eq!(caps.outcome, "ok");
    let search = rows.iter().find(|row| row.kind == "search").unwrap();
    assert_eq!(search.indexer_id, Some(indexer_id));
    assert_eq!(search.outcome, "failed");
    assert_eq!(search.result_count, None);
    assert_eq!(search.source, "interactive");
}

#[tokio::test]
async fn indexer_test_records_caps_rows_with_test_source() {
    let ok_server = MockServer::start().await;
    mount_caps(&ok_server, API_KEY, CAPS).await;
    mount_feed(
        &ok_server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let ok_id = app.add_indexer(&ok_server, API_KEY).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexers/{ok_id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = wait_for_rows(&app, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "caps");
    assert_eq!(rows[0].source, "test");
    assert_eq!(rows[0].outcome, "ok");
    assert_eq!(rows[0].result_count, None);
    assert_eq!(rows[0].indexer_id, Some(ok_id));

    let bad_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(xml(REJECTED))
        .mount(&bad_server)
        .await;
    let bad_id = app.add_named_indexer(&bad_server, "wrong-key", "Bad").await;
    let (status, _) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexers/{bad_id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let rows = wait_for_rows(&app, 2).await;
    let failed = rows
        .iter()
        .find(|row| row.indexer_id == Some(bad_id))
        .expect("the failed test row");
    assert_eq!(failed.kind, "caps");
    assert_eq!(failed.source, "test");
    assert_eq!(failed.outcome, "failed");
}

#[tokio::test]
async fn rss_sync_records_caps_and_rss_rows() {
    let server = MockServer::start().await;
    mount_caps(&server, API_KEY, CAPS).await;
    mount_feed(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let _ = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;

    api::rss::run(&app.state).await.unwrap();
    let rows = wait_for_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let caps = rows.iter().find(|row| row.kind == "caps").unwrap();
    assert_eq!(caps.indexer_id, Some(indexer_id));
    assert_eq!(caps.source, "rss");
    assert_eq!(caps.outcome, "ok");
    assert_eq!(caps.result_count, None);
    let rss = rows.iter().find(|row| row.kind == "rss").unwrap();
    assert_eq!(rss.indexer_id, Some(indexer_id));
    assert_eq!(rss.source, "rss");
    assert_eq!(rss.outcome, "ok");
    assert_eq!(rss.result_count, Some(1));
    assert!(rss.duration_ms >= 0);
}

#[tokio::test]
async fn automatic_search_records_automatic_caps_and_search_rows_without_a_grab() {
    let server = MockServer::start().await;
    mount_indexer(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 0, "{reply}");
    // No client serves the movie, so the grab is refused before any client
    // add is attempted and writes no grab row.
    let rows = wait_for_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let caps = rows.iter().find(|row| row.kind == "caps").unwrap();
    assert_eq!(caps.indexer_id, Some(indexer_id));
    assert_eq!(caps.source, "automatic");
    let search = rows.iter().find(|row| row.kind == "search").unwrap();
    assert_eq!(search.indexer_id, Some(indexer_id));
    assert_eq!(search.source, "automatic");
    assert_eq!(search.outcome, "ok");
    assert_eq!(search.result_count, Some(1));
    assert!(rows.iter().all(|row| row.kind != "grab"), "{rows:?}");
}

#[tokio::test]
async fn grab_records_only_client_add_attempts_without_download_urls() {
    let app = App::new().await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let server = MockServer::start().await;
    let indexer_id = {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Mock",
                    "url": "http://indexer.test/api",
                    "apiKey": API_KEY,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    };

    app.state.search_cache.insert(
        "failed".into(),
        cached_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            "The.Matrix.1999.720p",
        ),
    );
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "failed" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "no_download_client", "{reply}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (_, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 10)
        .await
        .unwrap();
    assert_eq!(
        total, 0,
        "a refusal before the client add writes no grab row"
    );

    // A client that refuses the torrent records a failed grab.
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&server)
        .await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rejected".into(),
        cached_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            "The.Matrix.1999.720p",
        ),
    );
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rejected" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_rejected", "{reply}");
    let rows = wait_for_rows(&app, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "grab");
    assert_eq!(rows[0].source, "interactive");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].result_count, None);
    assert_eq!(rows[0].indexer_id, Some(indexer_id));
    assert_eq!(rows[0].indexer_name, "Mock");
    server.verify().await;

    server.reset().await;
    mount_qbittorrent(&server, 1).await;
    app.state.search_cache.insert(
        "ok".into(),
        cached_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            "The.Matrix.1999.1080p.BluRay",
        ),
    );
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "ok" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = wait_for_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let ok = rows
        .iter()
        .find(|row| row.outcome == "ok")
        .expect("the successful grab row");
    assert_eq!(ok.kind, "grab");
    assert_eq!(ok.source, "interactive");
    assert_eq!(ok.result_count, None);
    assert_eq!(ok.indexer_id, Some(indexer_id));
    assert_eq!(ok.indexer_name, "Mock");
    let text = app.history("").await.to_string();
    assert!(!text.contains(API_KEY), "{text}");
    assert!(!text.contains(DOWNLOAD_URL), "{text}");
    assert!(!text.contains("magnet:"), "{text}");
    assert!(!text.contains("The.Matrix"), "{text}");
    server.verify().await;
}

#[tokio::test]
async fn rss_sync_records_its_caps_rss_and_grab_rows() {
    let server = MockServer::start().await;
    mount_caps(&server, API_KEY, CAPS).await;
    mount_feed(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid-matrix"),
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let _ = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;
    app.add_client(&client).await;

    api::rss::run(&app.state).await.unwrap();

    let rows = wait_for_rows(&app, 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.kind == "caps").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.kind == "rss").count(), 1);
    let grab = rows
        .iter()
        .find(|row| row.kind == "grab")
        .expect("rss grab row");
    assert_eq!(grab.indexer_id, Some(indexer_id));
    assert_eq!(grab.indexer_name, "Mock");
    assert_eq!(grab.source, "rss");
    assert_eq!(grab.outcome, "ok");
    assert_eq!(grab.result_count, None);
    assert!(rows.iter().all(|row| row.source == "rss"), "{rows:?}");
    let text = app.history("?kind=grab").await.to_string();
    assert!(!text.contains(DOWNLOAD_URL), "{text}");
    assert!(!text.contains("magnet:"), "{text}");
    client.verify().await;
}

#[tokio::test]
async fn a_failed_release_file_fetch_writes_a_failed_grab_row() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(500).set_body_string("tracker failed"))
        .expect(1)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 0).await;
    let app = App::new().await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, API_KEY).await;
    app.add_client(&client).await;
    let mut release = cached_release(
        movie_id,
        movie_profile_id,
        indexer_id,
        "The.Matrix.1999.1080p.BluRay.x264-GRP",
    );
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some(format!("{}/dl/1.torrent", tracker.uri()));
    app.state.search_cache.insert("rel".into(), release);

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rel" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    let rows = wait_for_rows(&app, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "grab");
    assert_eq!(rows[0].indexer_id, Some(indexer_id));
    assert_eq!(rows[0].indexer_name, "Mock");
    assert_eq!(rows[0].source, "interactive");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].result_count, None);
    assert!(app.state.search_cache.get("rel").is_some());
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn automatic_search_falls_back_to_the_next_accepted_release_after_a_404() {
    let tracker = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-BEST</title>
      <guid>guid-best</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <enclosure url="{}/dl/best.torrent" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="120" />
      <torznab:attr name="peers" value="140" />
    </item>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-SECOND</title>
      <guid>guid-second</guid>
      <pubDate>Sun, 22 Nov 2026 18:00:00 +0000</pubDate>
      <size>8589934592</size>
      <enclosure url="{}/dl/second.torrent" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="10" />
      <torznab:attr name="peers" value="20" />
    </item>
  </channel>
</rss>"#,
        tracker.uri(),
        tracker.uri()
    );
    mount_indexer(&tracker, API_KEY, feed_body).await;
    Mock::given(method("GET"))
        .and(path("/dl/best.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/second.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            include_bytes!("../../../fixtures/torrent/v1.torrent").to_vec(),
            "application/x-bittorrent",
        ))
        .expect(1)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, API_KEY).await;
    app.add_client(&client).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 1, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].release_title.ends_with("-SECOND"),
        "{}",
        rows[0].release_title
    );
    let history_rows = wait_for_rows(&app, 4).await;
    assert_eq!(history_rows.len(), 4, "{history_rows:?}");
    let grabs: Vec<_> = history_rows
        .iter()
        .filter(|row| row.kind == "grab")
        .collect();
    assert_eq!(grabs.len(), 2, "{history_rows:?}");
    let failed = grabs
        .iter()
        .find(|row| row.outcome == "failed")
        .expect("the failed first source attempt");
    assert_eq!(failed.indexer_id, Some(indexer_id));
    assert_eq!(failed.source, "automatic");
    let ok = grabs
        .iter()
        .find(|row| row.outcome == "ok")
        .expect("the successful second release attempt");
    assert_eq!(ok.indexer_id, Some(indexer_id));
    assert_eq!(ok.source, "automatic");
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn an_unclear_client_answer_stops_an_automatic_grab_after_one_attempt() {
    let indexer = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-BEST</title>
      <guid>guid-best</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="120" />
      <torznab:attr name="peers" value="140" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{MAGNET}" />
    </item>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-SECOND</title>
      <guid>guid-second</guid>
      <pubDate>Sun, 22 Nov 2026 18:00:00 +0000</pubDate>
      <size>8589934592</size>
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="10" />
      <torznab:attr name="peers" value="20" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{MAGNET}" />
    </item>
  </channel>
</rss>"#
    );
    mount_indexer(&indexer, API_KEY, feed_body).await;
    let client = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&client)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&client)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500).set_body_string("Fails."))
        .expect(1)
        .mount(&client)
        .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_indexer(&indexer, API_KEY).await;
    app.add_client(&client).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 0, "{reply}");
    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    let rows = wait_for_rows(&app, 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    let grabs: Vec<_> = rows.iter().filter(|row| row.kind == "grab").collect();
    assert_eq!(grabs.len(), 1, "{rows:?}");
    assert_eq!(grabs[0].source, "automatic");
    assert_eq!(grabs[0].outcome, "failed");
    client.verify().await;
}

#[tokio::test]
async fn an_existing_item_conflict_writes_no_grab_row() {
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 0).await;
    let app = App::new().await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&client, API_KEY).await;
    app.add_client(&client).await;
    let client_id = db::download_clients::list(&app.state.db)
        .await
        .unwrap()
        .remove(0)
        .model
        .id;
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: Some(indexer_id),
            download_client_id: Some(client_id),
            client_download_id: HASH.into(),
            release_title: "Existing.Release".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 4_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    app.state.search_cache.insert(
        "conflict".into(),
        cached_release(
            movie_id,
            profile_id,
            indexer_id,
            "The.Matrix.1999.1080p.BluRay.x264-GRP",
        ),
    );

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "conflict" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists", "{reply}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (rows, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 10)
        .await
        .unwrap();
    assert_eq!(
        total, 0,
        "an existing conflict writes no grab row: {rows:?}"
    );
    client.verify().await;
}

#[tokio::test]
async fn an_unreadable_client_secret_writes_no_grab_row() {
    let app = App::new().await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer = MockServer::start().await;
    let indexer_id = app.add_indexer(&indexer, API_KEY).await;
    db::download_clients::create(
        &app.state.db,
        db::download_clients::Values {
            name: "Sab".into(),
            kind: "sabnzbd".into(),
            url: "http://sab.test".into(),
            username: None,
            password: None,
            api_key: None,
            category: CATEGORY.into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let mut release = cached_release(
        movie_id,
        profile_id,
        indexer_id,
        "The.Matrix.1999.1080p.BluRay.x264-GRP",
    );
    release.protocol = "usenet".into();
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some("http://tracker.test/1.nzb".into());
    app.state.search_cache.insert("rel".into(), release);

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rel" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "client_api_key_missing", "{reply}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (rows, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 10)
        .await
        .unwrap();
    assert_eq!(total, 0, "a connect refusal writes no grab row: {rows:?}");
}

#[tokio::test]
async fn an_automatic_search_stops_after_five_source_attempts_across_releases() {
    let server = MockServer::start().await;
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
"#,
    );
    for index in 1..=6 {
        body.push_str(&format!(
            r#"    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-R{index}</title>
      <guid>guid-r{index}</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <enclosure url="{}/dl/{index}.torrent" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="{seeders}" />
      <torznab:attr name="peers" value="45" />
    </item>
"#,
            server.uri(),
            seeders = 100 - index,
        ));
    }
    body.push_str("  </channel>\n</rss>\n");
    mount_indexer(&server, API_KEY, body).await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/dl/[0-9]+\.torrent$"))
        .respond_with(ResponseTemplate::new(404))
        .expect(5)
        .mount(&server)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 0).await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_indexer(&server, API_KEY).await;
    app.add_client(&client).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 0, "{reply}");
    let rows = wait_for_rows(&app, 7).await;
    assert_eq!(rows.len(), 7, "{rows:?}");
    let grabs: Vec<_> = rows.iter().filter(|row| row.kind == "grab").collect();
    assert_eq!(grabs.len(), 5, "{rows:?}");
    assert!(grabs.iter().all(|row| row.outcome == "failed"), "{grabs:?}");
    server.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn an_evicted_release_is_skipped_by_an_automatic_search() {
    let server = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-BEST</title>
      <guid>guid-best</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="120" />
      <torznab:attr name="peers" value="140" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{MAGNET}" />
    </item>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-SECOND</title>
      <guid>guid-second</guid>
      <pubDate>Sun, 22 Nov 2026 18:00:00 +0000</pubDate>
      <size>8589934592</size>
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="10" />
      <torznab:attr name="peers" value="20" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{MAGNET}" />
    </item>
  </channel>
</rss>"#
    );
    mount_indexer(&server, API_KEY, feed_body).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::with_cache(SearchCache::with_config(Duration::from_secs(900), 1)).await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_indexer(&server, API_KEY).await;
    app.add_client(&client).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 1, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].release_title.ends_with("-SECOND"),
        "{}",
        rows[0].release_title
    );
    server.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn history_route_pages_filters_checks_permission_and_deleted_indexers() {
    let app = App::new().await;
    let first = {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Alpha",
                    "url": "http://alpha.test/api",
                    "apiKey": "alpha-key",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    };
    let second = {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Beta",
                    "url": "http://beta.test/api",
                    "apiKey": "beta-key",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    };
    for (indexer_id, name, kind, source, outcome, created_at) in [
        (
            first,
            "Alpha",
            Kind::Caps,
            Source::Interactive,
            Outcome::Ok,
            "2026-12-01T10:00:00.000Z",
        ),
        (
            first,
            "Alpha",
            Kind::Search,
            Source::Interactive,
            Outcome::Ok,
            "2026-12-01T10:00:01.000Z",
        ),
        (
            second,
            "Beta",
            Kind::Rss,
            Source::Rss,
            Outcome::Failed,
            "2026-12-01T10:00:02.000Z",
        ),
        (
            second,
            "Beta",
            Kind::Grab,
            Source::Automatic,
            Outcome::Failed,
            "2026-12-01T10:00:03.000Z",
        ),
    ] {
        insert_row(
            &app,
            Some(indexer_id),
            name,
            kind,
            source,
            outcome,
            created_at,
        )
        .await;
    }

    let page = app.history("").await;
    assert_eq!(page["total"], 4, "{page}");
    let first_item = &page["items"][0];
    assert_eq!(first_item["kind"], "grab");
    assert_eq!(first_item["indexerId"], second);
    assert_eq!(first_item["indexerName"], "Beta");
    assert_eq!(first_item["source"], "automatic");
    assert_eq!(first_item["outcome"], "failed");
    assert_eq!(first_item["createdAt"], "2026-12-01T10:00:03.000Z");

    let paged = app.history("?page=2&pageSize=2").await;
    assert_eq!(paged["total"], 4, "{paged}");
    assert_eq!(paged["items"].as_array().unwrap().len(), 2);
    assert_eq!(paged["items"][0]["kind"], "search");
    assert_eq!(paged["items"][1]["kind"], "caps");
    let beyond = app.history("?page=3&pageSize=2").await;
    assert_eq!(beyond["page"], 3);
    assert_eq!(beyond["pageSize"], 2);
    assert_eq!(beyond["total"], 4);
    assert_eq!(beyond["items"], json!([]));
    let huge = app.history("?page=18446744073709551615&pageSize=2").await;
    assert_eq!(huge["total"], 4);
    assert_eq!(huge["items"], json!([]));

    assert_eq!(
        app.history(&format!("?indexerId={first}")).await["total"],
        2
    );
    assert_eq!(app.history("?kind=rss").await["items"][0]["kind"], "rss");
    assert_eq!(
        app.history("?source=automatic").await["items"][0]["kind"],
        "grab"
    );
    assert_eq!(app.history("?outcome=failed").await["total"], 2);
    assert_eq!(
        app.history(&format!("?kind=search&outcome=ok&indexerId={first}"))
            .await["total"],
        1
    );

    for query in [
        "?page=0",
        "?pageSize=0",
        "?pageSize=501",
        "?kind=unknown",
        "?source=unknown",
        "?outcome=unknown",
    ] {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/indexers/history{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {reply}");
        assert_eq!(reply["code"], "validation", "{query}: {reply}");
    }

    let reader = app.member("reader@example.com", &["indexers:read"]).await;
    let (status, _, reply) = app
        .send(Method::GET, "/api/v1/indexers/history", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["total"], 4);
    let other = app.member("other@example.com", &["library:read"]).await;
    let (status, _, reply) = app
        .send(Method::GET, "/api/v1/indexers/history", Some(&other), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");

    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/indexers/{second}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let page = app.history("?kind=grab").await;
    assert_eq!(page["total"], 1, "{page}");
    assert_eq!(page["items"][0]["indexerId"], Value::Null);
    assert_eq!(page["items"][0]["indexerName"], "Beta");
    assert_eq!(
        app.history(&format!("?indexerId={second}")).await["total"],
        0
    );
    // The history route does not shadow GET /indexers/{id}.
    let (status, reply) = app
        .owner(Method::GET, &format!("/api/v1/indexers/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Alpha");
}

#[tokio::test]
async fn statistics_limit_use_reads_the_live_limit_counters() {
    let server = MockServer::start().await;
    mount_caps(&server, API_KEY, CAPS).await;
    mount_feed(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({
                "queryLimit": 10,
                "queryLimitPeriod": "hour",
                "grabLimit": 3,
                "grabLimitPeriod": "day",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexers/{indexer_id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let now = db::now();
    db::indexer_history::insert(
        &app.state.db,
        Entry {
            indexer_id: Some(indexer_id),
            indexer_name: "Mock".into(),
            kind: Kind::Search,
            source: Source::Interactive,
            result_count: Some(2),
            duration_ms: 10,
            outcome: Outcome::Ok,
            created_at: now,
        },
    )
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let history = app.history("?pageSize=10").await;
        if history["total"].as_u64().unwrap_or(0) >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the test endpoint history row was not written: {history}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stats = app.statistics("?period=day").await;
    let row = &stats["indexers"][0];
    assert_eq!(row["queries"], 2, "{stats}");
    let expected = json!({
        "queries": 1,
        "grabs": 0,
        "queryLimit": 10,
        "queryPeriod": "hour",
        "grabLimit": 3,
        "grabPeriod": "day"
    });
    assert_eq!(row["currentHour"], expected, "{stats}");
    assert_eq!(row["currentDay"], expected, "{stats}");
    let hourly = app.statistics("?period=hour").await;
    assert_eq!(hourly["indexers"][0]["currentDay"], expected, "{hourly}");
}

#[tokio::test]
async fn statistics_periods_filter_the_history_window() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Alpha",
                "url": "http://alpha.test/api",
                "apiKey": "alpha-key",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let indexer_id = i32::try_from(reply["id"].as_i64().unwrap()).unwrap();
    let now = Utc::now();
    for (age, duration_ms) in [
        (ChronoDuration::minutes(10), 10),
        (ChronoDuration::hours(2), 20),
        (ChronoDuration::days(3), 30),
        (ChronoDuration::days(12), 40),
    ] {
        db::indexer_history::insert(
            &app.state.db,
            Entry {
                indexer_id: Some(indexer_id),
                indexer_name: "Alpha".into(),
                kind: Kind::Search,
                source: Source::Automatic,
                result_count: Some(1),
                duration_ms,
                outcome: Outcome::Ok,
                created_at: (now - age).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            },
        )
        .await
        .unwrap();
    }
    for (period, queries, average) in [
        ("hour", 1, 10.0),
        ("day", 2, 15.0),
        ("week", 3, 20.0),
        ("month", 4, 25.0),
        ("all", 4, 25.0),
    ] {
        let stats = app.statistics(&format!("?period={period}")).await;
        let row = &stats["indexers"][0];
        assert_eq!(row["queries"], queries, "{period}: {stats}");
        assert_eq!(row["averageAnswerMs"], average, "{period}: {stats}");
        assert_eq!(stats["period"], period, "{period}: {stats}");
    }
}

#[tokio::test]
async fn statistics_match_history_rows_and_include_idle_indexers() {
    let app = App::new().await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let alpha = {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Alpha",
                    "url": "http://alpha.test/api",
                    "apiKey": "alpha-key",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    };
    let beta = {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Beta",
                    "url": "http://beta.test/api",
                    "apiKey": "beta-key",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    };
    let now = db::now();
    let insert =
        |kind: Kind, source: Source, outcome: Outcome, duration_ms: i64, created_at: &str| {
            let db = app.state.db.clone();
            let created_at = created_at.to_owned();
            async move {
                db::indexer_history::insert(
                    &db,
                    Entry {
                        indexer_id: Some(alpha),
                        indexer_name: "Alpha".into(),
                        kind,
                        source,
                        result_count: matches!(kind, Kind::Search | Kind::Rss).then_some(2),
                        duration_ms,
                        outcome,
                        created_at,
                    },
                )
                .await
                .unwrap();
            }
        };
    insert(Kind::Search, Source::Interactive, Outcome::Ok, 10, &now).await;
    insert(Kind::Rss, Source::Rss, Outcome::Failed, 30, &now).await;
    insert(Kind::Caps, Source::Automatic, Outcome::Ok, 20, &now).await;
    insert(Kind::Grab, Source::Automatic, Outcome::Ok, 0, &now).await;
    insert(Kind::Search, Source::Automatic, Outcome::Ok, 100, OLD).await;
    insert(Kind::Grab, Source::Automatic, Outcome::Failed, 0, OLD).await;

    let mut modern = db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: Some(alpha),
            download_client_id: None,
            client_download_id: "modern".into(),
            release_title: "Modern".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    modern.imported_at = Some(now.clone());
    db::entities::downloads::ActiveModel::from(modern)
        .update(&app.state.db)
        .await
        .unwrap();

    let old_download = db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: Some(alpha),
            download_client_id: None,
            client_download_id: "old".into(),
            release_title: "Old".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    let mut old_download: db::entities::downloads::ActiveModel = old_download.into();
    old_download.grabbed_at = Set(OLD.into());
    old_download.imported_at = Set(Some(OLD.into()));
    old_download.update(&app.state.db).await.unwrap();

    let stats = app.statistics("?period=day").await;
    assert_eq!(stats["period"], "day", "{stats}");
    assert!(stats["since"].is_string(), "{stats}");
    let rows = stats["indexers"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{stats}");
    assert_eq!(rows[0]["indexerId"], alpha);
    assert_eq!(rows[0]["indexerName"], "Alpha");
    assert_eq!(rows[0]["queries"], 3, "{stats}");
    assert_eq!(rows[0]["grabs"], 1, "{stats}");
    assert_eq!(rows[0]["failures"], 1, "{stats}");
    assert_eq!(rows[0]["averageAnswerMs"], 20.0, "{stats}");
    assert_eq!(rows[0]["imports"], 1, "{stats}");
    // History rows alone do not move the live limit counters.
    assert_eq!(
        rows[0]["currentHour"],
        json!({
            "queries": 0,
            "grabs": 0,
            "queryLimit": 0,
            "queryPeriod": "day",
            "grabLimit": 0,
            "grabPeriod": "day"
        })
    );
    assert_eq!(
        rows[0]["currentDay"],
        json!({
            "queries": 0,
            "grabs": 0,
            "queryLimit": 0,
            "queryPeriod": "day",
            "grabLimit": 0,
            "grabPeriod": "day"
        })
    );

    // The idle indexer is reported with zero figures, not an error.
    assert_eq!(rows[1]["indexerId"], beta);
    assert_eq!(rows[1]["queries"], 0, "{stats}");
    assert_eq!(rows[1]["grabs"], 0, "{stats}");
    assert_eq!(rows[1]["failures"], 0, "{stats}");
    assert_eq!(rows[1]["averageAnswerMs"], 0.0, "{stats}");
    assert_eq!(rows[1]["imports"], 0, "{stats}");
    assert_eq!(
        rows[1]["currentHour"],
        json!({
            "queries": 0,
            "grabs": 0,
            "queryLimit": 0,
            "queryPeriod": "day",
            "grabLimit": 0,
            "grabPeriod": "day"
        })
    );
    assert_eq!(
        rows[1]["currentDay"],
        json!({
            "queries": 0,
            "grabs": 0,
            "queryLimit": 0,
            "queryPeriod": "day",
            "grabLimit": 0,
            "grabPeriod": "day"
        })
    );

    let all = app.statistics("?period=all").await;
    assert_eq!(all["since"], Value::Null, "{all}");
    let alpha_all = &all["indexers"][0];
    assert_eq!(alpha_all["queries"], 4, "{all}");
    assert_eq!(alpha_all["grabs"], 2, "{all}");
    assert_eq!(alpha_all["failures"], 2, "{all}");
    assert_eq!(alpha_all["averageAnswerMs"], 40.0, "{all}");
    assert_eq!(alpha_all["imports"], 2, "{all}");

    // The figures agree with the history listing.
    let history = app
        .history(&format!("?indexerId={alpha}&pageSize=500"))
        .await;
    assert_eq!(history["total"], 6, "{history}");
    let items = history["items"].as_array().unwrap();
    assert_eq!(
        items.iter().filter(|item| item["kind"] != "grab").count(),
        4
    );
    assert_eq!(
        items.iter().filter(|item| item["kind"] == "grab").count(),
        2
    );
    assert_eq!(
        items
            .iter()
            .filter(|item| item["outcome"] == "failed")
            .count(),
        2
    );

    let (status, reply) = app
        .owner(Method::GET, "/api/v1/indexers/statistics?period=year", None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation", "{reply}");

    let reader = app
        .member("reader-stat@example.com", &["indexers:read"])
        .await;
    let (status, _, reply) = app
        .send(
            Method::GET,
            "/api/v1/indexers/statistics",
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let other = app
        .member("other-stat@example.com", &["library:read"])
        .await;
    let (status, _, reply) = app
        .send(
            Method::GET,
            "/api/v1/indexers/statistics",
            Some(&other),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");

    let (status, metrics) = app.text("/api/v1/metrics", &app.owner).await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    assert!(
        metrics.contains("unseenarr_indexer_requests_total{kind=\"search\",outcome=\"ok\"} 2"),
        "{metrics}"
    );
    assert!(
        metrics.contains("unseenarr_indexer_requests_total{kind=\"grab\",outcome=\"failed\"} 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("unseenarr_indexer_grabs_imported_total 2"),
        "{metrics}"
    );
    assert!(
        metrics.contains("# TYPE unseenarr_indexer_requests_total gauge"),
        "{metrics}"
    );
    assert!(
        metrics.contains("# TYPE unseenarr_indexer_grabs_imported_total gauge"),
        "{metrics}"
    );
}

#[tokio::test]
async fn retention_setting_and_task_prune_old_indexer_history() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Mock",
                "url": "http://indexer.test/api",
                "apiKey": API_KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let indexer_id = i32::try_from(reply["id"].as_i64().unwrap()).unwrap();

    insert_row(
        &app,
        Some(indexer_id),
        "Mock",
        Kind::Search,
        Source::Automatic,
        Outcome::Ok,
        OLD,
    )
    .await;
    let now = db::now();
    insert_row(
        &app,
        Some(indexer_id),
        "Mock",
        Kind::Search,
        Source::Automatic,
        Outcome::Ok,
        &now,
    )
    .await;

    let (status, settings) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["indexerHistoryRetentionDays"], 0, "{settings}");
    assert_eq!(
        api::retention::prune_indexer_history(&app.state)
            .await
            .unwrap(),
        0,
        "zero retention keeps old rows"
    );
    let (_, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 2);

    for invalid in [-1, 3651] {
        let (status, reply) = app
            .owner(
                Method::PUT,
                "/api/v1/settings/retention",
                Some(json!({ "indexerHistoryRetentionDays": invalid })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["code"], "validation", "{reply}");
    }

    let (status, settings) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "indexerHistoryRetentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["indexerHistoryRetentionDays"], 30, "{settings}");
    let (_, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 1, "the old row is pruned at once");

    insert_row(
        &app,
        Some(indexer_id),
        "Mock",
        Kind::Search,
        Source::Automatic,
        Outcome::Ok,
        OLD,
    )
    .await;
    let removed = api::retention::prune_indexer_history(&app.state)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    let (_, total) = db::indexer_history::list_page(&app.state.db, &Filter::default(), 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 1);
}

#[tokio::test]
async fn retention_setting_can_be_overridden_by_environment() {
    let app = App::with_overrides(Overrides::from_vars([(
        "UNSEENARR_SETTING_INDEXER_HISTORY_RETENTION_DAYS".to_owned(),
        "7".to_owned(),
    )]))
    .await;
    let (status, settings) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["indexerHistoryRetentionDays"], 7, "{settings}");
    assert_eq!(
        settings["overridden"],
        json!(["indexerHistoryRetentionDays"]),
        "{settings}"
    );
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "indexerHistoryRetentionDays": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden", "{reply}");
}

#[tokio::test]
async fn a_search_succeeds_when_the_history_table_cannot_be_written() {
    let server = MockServer::start().await;
    mount_indexer(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_indexer(&server, API_KEY).await;
    app.state
        .db
        .execute_unprepared("DROP TABLE indexer_history")
        .await
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[tokio::test]
async fn a_blocked_history_write_does_not_slow_a_search() {
    let server = MockServer::start().await;
    mount_indexer(
        &server,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid:matrix"),
    )
    .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_indexer(&server, API_KEY).await;

    // Hold SQLite's write lock so any awaited history insert would block, and
    // queue more rows than the database connection pool has connections so a
    // per-row background task would exhaust the pool and stall the searches.
    let txn = db::begin_immediate(&app.state.db).await.unwrap();
    let started = Instant::now();
    for _ in 0..12 {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/movies/{movie_id}/releases"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "the searches waited {elapsed:?} for the history writes"
    );
    txn.rollback().await.unwrap();
    let rows = wait_for_rows(&app, 13).await;
    assert_eq!(rows.len(), 13, "{rows:?}");
}

#[tokio::test]
async fn rss_sync_records_each_paged_request() {
    let server = MockServer::start().await;
    mount_caps(&server, API_KEY, PAGED_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param_is_missing("offset"))
        .respond_with(xml(&feed(
            "Other.Movie.2020.1080p.BluRay.x264-GRP",
            "guid-page-one",
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "1"))
        .respond_with(xml(&feed(
            "Other.Movie.2020.1080p.BluRay.x264-GRP",
            "guid-page-two",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let app = App::new().await;
    let _ = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, API_KEY).await;
    db::indexers::set_rss_last_seen(&app.state.db, indexer_id, "guid-page-two", None)
        .await
        .unwrap();

    api::rss::run(&app.state).await.unwrap();

    let rows = wait_for_rows(&app, 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(
        rows.iter().filter(|row| row.kind == "rss").count(),
        2,
        "{rows:?}"
    );
    assert_eq!(rows.iter().filter(|row| row.kind == "caps").count(), 1);
    for row in rows.iter().filter(|row| row.kind == "rss") {
        assert_eq!(row.indexer_id, Some(indexer_id));
        assert_eq!(row.source, "rss");
        assert_eq!(row.result_count, Some(1));
        assert_eq!(row.outcome, "ok");
    }
    server.verify().await;
    let text = app.history("").await.to_string();
    assert!(!text.contains(API_KEY), "{text}");
    assert!(!text.contains(DOWNLOAD_URL), "{text}");
}

#[tokio::test]
async fn grabbing_a_grouped_source_records_that_sources_indexer() {
    let alpha = MockServer::start().await;
    mount_indexer(
        &alpha,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid-alpha-source"),
    )
    .await;
    let beta = MockServer::start().await;
    mount_indexer(
        &beta,
        API_KEY,
        feed("The.Matrix.1999.1080p.BluRay.x264-GRP", "guid-beta-source"),
    )
    .await;
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie().await;
    let alpha_id = app.add_named_indexer(&alpha, API_KEY, "Alpha").await;
    let beta_id = app
        .add_indexer_with_priority(&beta, API_KEY, "Beta", 10)
        .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    let release = &releases[0];
    assert_eq!(release["indexerId"], beta_id, "{release}");
    let sources = release["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{release}");
    let alpha_source_id = sources
        .iter()
        .find(|source| source["indexerId"] == alpha_id)
        .expect("Alpha source")["id"]
        .as_str()
        .expect("source id")
        .to_owned();

    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    app.add_client(&client).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": alpha_source_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    client.verify().await;

    let rows = wait_for_rows(&app, 5).await;
    assert_eq!(rows.len(), 5, "{rows:?}");
    let grab = rows
        .iter()
        .find(|row| row.kind == "grab")
        .expect("grab history row");
    assert_eq!(grab.indexer_id, Some(alpha_id));
    assert_eq!(grab.indexer_name, "Alpha");
    assert_eq!(grab.source, "interactive");
    assert_eq!(grab.outcome, "ok");
    let text = app.history("?kind=grab").await.to_string();
    assert!(!text.contains(DOWNLOAD_URL), "{text}");
    assert!(!text.contains("magnet:"), "{text}");
}
