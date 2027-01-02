//! Automatic search for missing monitored movies (issue #69,
//! docs/06-state-machines.md).
use std::collections::BTreeMap;
use std::time::Duration;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{episodes, history, movie_profiles, quality_profiles, root_folders};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const KEY: &str = "indexer-key";
const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const MIB: u64 = 1024 * 1024;

const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");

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

    async fn create_role(&self, name: &str, permissions: &[&str]) -> i32 {
        let (status, body) = self
            .owner(
                Method::POST,
                "/api/v1/roles",
                Some(json!({ "name": name, "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_i64().unwrap() as i32
    }

    async fn create_user(&self, email: &str, role_assignments: Value) -> String {
        let (status, created) = self
            .owner(
                Method::POST,
                "/api/v1/users",
                Some(json!({
                    "name": email,
                    "email": email,
                    "password": PASSWORD,
                    "roleAssignments": role_assignments,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let (status, cookie, reply) = self
            .send(
                Method::POST,
                "/api/auth/sign-in/email",
                None,
                Some(json!({ "email": email, "password": PASSWORD })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        cookie.unwrap()
    }

    async fn add_indexer(&self, server: &MockServer) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({ "name": "Alpha", "url": server.uri(), "apiKey": KEY })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn add_named_indexer(&self, server: &MockServer, name: &str) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({ "name": name, "url": server.uri(), "apiKey": KEY })),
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

    /// A monitored movie with one profile and no file.
    async fn seed_movie(&self, tmdb_id: i32, imdb_id: &str, title: &str, sort: &str, dates: Dates) {
        let folder = match root_folders::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
        {
            Some(folder) => folder,
            None => root_folders::ActiveModel {
                path: Set("/movies".into()),
                created_at: Set(db::now()),
                ..Default::default()
            }
            .insert(&self.state.db)
            .await
            .unwrap(),
        };
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        db::movies::create(
            &self.state.db,
            db::movies::NewMovie {
                metadata: db::movies::Metadata {
                    tmdb_id,
                    imdb_id: Some(imdb_id.into()),
                    title: title.into(),
                    original_title: None,
                    original_language: None,
                    sort_title: sort.into(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: dates.in_cinemas,
                    digital_release: dates.digital,
                    physical_release: dates.physical,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: format!("{title} (1999)"),
                monitored: true,
                minimum_availability: dates.minimum.into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
    }

    /// The setup quality profile stops at Bluray-1080p and allows upgrades if `upgrade_allowed`.
    async fn set_bluray_cutoff(&self, upgrade_allowed: bool) {
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let mut profile: quality_profiles::ActiveModel = profile.into();
        profile.upgrade_allowed = Set(upgrade_allowed);
        profile.cutoff_quality_id = Set(7);
        profile.items = Set(json!([
            { "type": "quality", "qualityId": 3, "allowed": true },
            { "type": "quality", "qualityId": 7, "allowed": true }
        ]));
        profile.update(&self.state.db).await.unwrap();
    }

    /// Gives the primary profile a managed file of `quality_id`.
    async fn manage_file(&self, tmdb_id: i32, quality_id: i32) {
        let movie = db::movies::find_movie_by_tmdb_id(&self.state.db, tmdb_id)
            .await
            .unwrap()
            .unwrap();
        let ids = db::movies::adopt_files(
            &self.state.db,
            movie.model.id,
            &[db::movies::NewFile {
                relative_path: "The Matrix (1999)/The.Matrix.1999.1080p.mkv".into(),
                size: 5_000 * MIB as i64,
                quality_id,
                scene_name: None,
                release_group: None,
                edition: None,
                languages: Vec::new(),
                indexer_flags: None,
            }],
        )
        .await
        .unwrap();
        db::movies::set_managed_file(&self.state.db, movie.profiles[0].id, Some(ids[0]))
            .await
            .unwrap();
    }
}

#[derive(Default)]
struct Dates {
    minimum: &'static str,
    in_cinemas: Option<String>,
    digital: Option<String>,
    physical: Option<String>,
}

impl Dates {
    fn released() -> Self {
        Self {
            minimum: "released",
            physical: Some("2020-01-01".into()),
            ..Self::default()
        }
    }
}

async fn mount_indexer(server: &MockServer, items: u64) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    let feed = torznab_feed();
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&feed))
        .expect(items)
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
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(adds)
        .mount(server)
        .await;
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

fn torznab_feed() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-ALPHA</title>
      <guid>alpha-bluray</guid>
      <size>{size}</size>
      <enclosure url="http://alpha.test/dl/bluray" length="{size}" type="application/x-bittorrent" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="seeders" value="50" />
      <torznab:attr name="peers" value="60" />
      <torznab:attr name="category" value="2000" />
    </item>
  </channel>
</rss>
"#,
        size = 10_000 * MIB
    )
}

/// Runs share the process-wide in-flight claims, keyed by profile id, and every
/// test database starts at profile id 1: tests that search run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn downloads(app: &App) -> Vec<db::entities::downloads::Model> {
    db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_available_missing_movie_is_searched_and_grabbed() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(summary.grabbed, 1);
    let rows = downloads(&app).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "queued");
    assert_eq!(
        rows[0].release_title,
        "The.Matrix.1999.1080p.BluRay.x264-ALPHA"
    );
    let events = history::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, "grabbed");
}

#[tokio::test]
async fn a_movie_before_its_minimum_availability_is_skipped() {
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 0).await;
    let app = App::new().await;
    app.seed_movie(
        603,
        "tt0133093",
        "The Matrix",
        "matrix",
        Dates {
            minimum: "released",
            ..Dates::default()
        },
    )
    .await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary, api::missing_search::SearchSummary::default());
    assert!(downloads(&app).await.is_empty());
}

#[tokio::test]
async fn the_run_limit_bounds_the_searched_items() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.seed_movie(
        604,
        "tt0234215",
        "The Matrix Reloaded",
        "matrix reloaded",
        Dates::released(),
    )
    .await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(downloads(&app).await.len(), 1);
}

#[tokio::test]
async fn search_now_searches_one_movie() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    let movie = db::movies::find_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{}/search", movie.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1);
    assert_eq!(reply["grabbed"], 1);
    assert_eq!(downloads(&app).await.len(), 1);
}

#[tokio::test]
async fn paused_automation_skips_the_scheduled_run_but_not_manual_search() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_bool(&app.state.db, "automation.paused", true)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary, api::missing_search::SearchSummary::default());
    assert!(downloads(&app).await.is_empty());

    let movie = db::movies::find_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{}/search", movie.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1);
    assert_eq!(reply["grabbed"], 1);
    assert_eq!(downloads(&app).await.len(), 1);
}

#[tokio::test]
async fn a_file_below_the_cutoff_is_searched_for_an_upgrade() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(true).await;
    app.manage_file(603, 3).await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(summary.grabbed, 1);
    let rows = downloads(&app).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].release_title,
        "The.Matrix.1999.1080p.BluRay.x264-ALPHA"
    );
}

#[tokio::test]
async fn search_now_searches_a_below_cutoff_file_for_an_upgrade() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(true).await;
    app.manage_file(603, 3).await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    let movie = db::movies::find_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{}/search", movie.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1);
    assert_eq!(reply["grabbed"], 1);
    assert_eq!(downloads(&app).await.len(), 1);
}

#[tokio::test]
async fn search_now_does_not_search_a_file_at_the_cutoff() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(true).await;
    app.manage_file(603, 7).await;
    app.add_indexer(&indexer).await;
    let movie = db::movies::find_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{}/search", movie.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 0);
    assert_eq!(reply["grabbed"], 0);
    assert!(downloads(&app).await.is_empty());
}

#[tokio::test]
async fn a_file_at_the_cutoff_is_not_searched() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(true).await;
    app.manage_file(603, 7).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    assert_eq!(
        db::movies::wanted(&app.state.db, usize::MAX)
            .await
            .unwrap()
            .len(),
        1,
        "the db must offer upgrade-allowed files"
    );

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary, api::missing_search::SearchSummary::default());
    assert!(downloads(&app).await.is_empty());
}

#[tokio::test]
async fn a_file_on_a_profile_that_disallows_upgrades_is_not_searched() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    app.manage_file(603, 3).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    assert!(
        db::movies::wanted(&app.state.db, usize::MAX)
            .await
            .unwrap()
            .is_empty(),
        "the db must not offer a file when upgrades are off"
    );

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary, api::missing_search::SearchSummary::default());
    assert!(downloads(&app).await.is_empty());
}

#[tokio::test]
async fn a_setting_read_error_fails_closed_as_paused() {
    let (db, _dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    state.db.clone().close().await.unwrap();

    assert_eq!(
        api::missing_search::run(&state).await.unwrap(),
        api::missing_search::SearchSummary::default()
    );
    api::rss::run(&state).await.unwrap();
}

async fn mount_empty_indexer(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    let empty = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel></channel>
</rss>
"#;
    for endpoint in ["movie", "tvsearch"] {
        Mock::given(method("GET"))
            .and(query_param("t", endpoint))
            .respond_with(xml(empty))
            .mount(server)
            .await;
    }
}

fn tv_feed_with_hash(title: &str, guid: &str, size: u64, hash: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <description>test release</description>
      <size>{size}</size>
      <torznab:attr name="seeders" value="10" />
      <torznab:attr name="peers" value="12" />
      <torznab:attr name="infohash" value="{hash}" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{hash}&amp;dn=x" />
    </item>
  </channel>
</rss>
"#
    )
}

async fn mount_tv_feed_indexer_with_hash(
    server: &MockServer,
    title: &str,
    guid: &str,
    size: u64,
    hash: &str,
) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
        .respond_with(xml(&tv_feed_with_hash(title, guid, size, hash)))
        .mount(server)
        .await;
}

async fn mount_tv_feed_indexer(server: &MockServer, title: &str, guid: &str, size: u64) {
    mount_tv_feed_indexer_with_hash(server, title, guid, size, HASH).await;
}

async fn mount_failing_indexer(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(500))
        .mount(server)
        .await;
}

fn movie_feed(items: &[(&str, &str, &str)]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
"#,
    );
    for (title, guid, hash) in items {
        body.push_str(&format!(
            r#"    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <size>{size}</size>
      <enclosure url="http://alpha.test/dl/{guid}" length="{size}" type="application/x-bittorrent" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{hash}" />
      <torznab:attr name="infohash" value="{hash}" />
      <torznab:attr name="seeders" value="50" />
      <torznab:attr name="peers" value="60" />
      <torznab:attr name="category" value="2000" />
    </item>
"#,
            size = 10_000 * MIB
        ));
    }
    body.push_str("  </channel>\n</rss>\n");
    body
}

async fn mount_movie_feed(server: &MockServer, items: &[(&str, &str, &str)]) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    let feed = movie_feed(items);
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&feed))
        .mount(server)
        .await;
}

async fn seed_wanted_show(app: &App) -> (i32, i32) {
    let (show_id, episode_ids) = seed_wanted_show_episodes(app, &[1]).await;
    (show_id, episode_ids[0])
}

async fn seed_wanted_show_episodes(app: &App, numbers: &[i32]) -> (i32, Vec<i32>) {
    let folder = root_folders::ActiveModel {
        path: Set("/tv".into()),
        media_kind: Set("show".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episodes = numbers
        .iter()
        .map(|&number| db::shows::EpisodeMetadata {
            tmdb_id: 0,
            tvdb_id: Some(7880400 + number),
            episode_number: number,
            absolute_number: Some(number),
            title: format!("Episode {number}"),
            overview: None,
            air_date: Some(format!("2020-01-{number:02}")),
            air_date_utc: Some(format!("2020-01-{number:02}T00:00:00Z")),
            runtime: Some(60),
        })
        .collect();
    let show = db::shows::create(
        &app.state.db,
        db::shows::NewShow {
            metadata: db::shows::Metadata {
                tmdb_id: 1399,
                tvdb_id: Some(78804),
                imdb_id: Some("tt0944947".into()),
                title: "Example Show".into(),
                original_title: None,
                original_language: None,
                sort_title: "example show".into(),
                year: 2026,
                overview: None,
                runtime: Some(60),
                status: "continuing".into(),
                network: None,
                poster_path: None,
                proposed_series_type: "standard".into(),
                alternative_titles: Vec::new(),
                seasons: vec![db::shows::SeasonMetadata {
                    season_number: 1,
                    episodes,
                }],
            },
            metadata_provider: "tvdb".into(),
            root_folder_id: folder.id,
            folder_name: "Example Show".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap();
    let episode_ids = db::shows::episodes_of(&app.state.db, show.id)
        .await
        .unwrap()
        .into_iter()
        .map(|episode| episode.id)
        .collect();
    (show.id, episode_ids)
}

async fn search_times(state: &AppState) -> BTreeMap<String, String> {
    let mut times = BTreeMap::new();
    for profile in movie_profiles::Entity::find().all(&state.db).await.unwrap() {
        if let Some(at) = profile.last_search_at {
            times.insert(format!("movie-profile:{}", profile.id), at);
        }
    }
    for episode in episodes::Entity::find().all(&state.db).await.unwrap() {
        if let Some(at) = episode.last_search_at {
            times.insert(format!("episode:{}", episode.id), at);
        }
    }
    times
}

#[tokio::test]
async fn wanted_items_share_the_oldest_search_order_across_runs_and_a_restart() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    for (offset, sort) in ["alpha", "beta", "gamma", "delta", "epsilon"]
        .into_iter()
        .enumerate()
    {
        app.seed_movie(
            700 + offset as i32,
            &format!("tt000070{offset}"),
            &format!("Wanted {sort}"),
            sort,
            Dates::released(),
        )
        .await;
    }
    let (_, episode_id) = seed_wanted_show(&app).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        2,
    )
    .await
    .unwrap();

    let first = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(
        first.searched, 2,
        "the episode turn's season and episode searches both count"
    );
    assert_eq!(first.grabbed, 0);
    let after_first = search_times(&app.state).await;
    assert_eq!(
        after_first.len(),
        1,
        "the episode turn used both search slots"
    );
    let first_keys: Vec<String> = after_first.keys().cloned().collect();
    assert!(
        first_keys
            .iter()
            .any(|key| key == &format!("episode:{episode_id}")),
        "the wanted episode shares the run limit with movies: {first_keys:?}"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(second.searched, 2);
    let after_second = search_times(&app.state).await;
    assert_eq!(
        after_second.len(),
        3,
        "unsearched items come before repeats"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    let third = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(third.searched, 2);
    assert_eq!(
        search_times(&app.state).await.len(),
        5,
        "unsearched items come before repeats"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    let fourth = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(fourth.searched, 3, "the episode fallback overshoots by one");
    let before_restart = search_times(&app.state).await;
    assert_eq!(
        before_restart.len(),
        6,
        "every wanted item was searched once"
    );
    assert!(before_restart.contains_key(&format!("episode:{episode_id}")));

    let mut oldest: Vec<(String, String)> = before_restart
        .iter()
        .map(|(key, at)| (at.clone(), key.clone()))
        .collect();
    oldest.sort();
    let mut expected: Vec<String> = oldest.into_iter().take(2).map(|(_, key)| key).collect();
    expected.sort();

    let dir = app._dir.path().to_path_buf();
    app.state.db.clone().close().await.unwrap();
    let db = db::connect(&dir).await.unwrap();
    let restarted = AppState::new(db, "test secret", None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let fifth = api::missing_search::run(&restarted).await.unwrap();
    assert_eq!(fifth.searched, 2);
    let after_restart = search_times(&restarted).await;
    let mut changed: Vec<String> = after_restart
        .iter()
        .filter(|(key, at)| before_restart.get(*key) != Some(*at))
        .map(|(key, _)| key.clone())
        .collect();
    changed.sort();
    assert_eq!(
        changed, expected,
        "the oldest items stay first after a restart"
    );
}

#[tokio::test]
async fn every_wanted_episode_gets_its_own_turn_when_a_season_search_finds_nothing() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    let (_, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    assert_eq!(episode_ids.len(), 3);
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let mut after_first = 0;
    for (run, expected) in [2, 1, 1].into_iter().enumerate() {
        let summary = api::missing_search::run(&app.state).await.unwrap();
        assert_eq!(summary.searched, expected, "run {run}");
        if run == 0 {
            after_first = search_times(&app.state).await.len();
        }
    }

    let requests = indexer.received_requests().await.unwrap();
    let individual: Vec<u32> = requests
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find_map(|(key, value)| (key == "ep").then(|| value.parse().ok()).flatten())
        })
        .collect();
    assert_eq!(
        individual,
        [1, 2, 3],
        "each wanted episode of the season must get its own turn"
    );
    let season_searches = requests
        .iter()
        .filter(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=tvsearch"))
                && !request.url.query_pairs().any(|(key, _)| key == "ep")
        })
        .count();
    assert_eq!(
        season_searches, 1,
        "the pack is searched once per cycle, on the first wanted episode's turn"
    );
    assert_eq!(
        after_first, 1,
        "a failed season search stamps only the episode whose turn it is"
    );
}
#[tokio::test]
async fn an_active_episode_does_not_hold_the_front_of_a_fully_wanted_season() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    let profile = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(profile.id),
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-episode".into(),
            release_title: "Example.Show.S01E01.1080p.WEB-DL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    for run in 0..4 {
        let summary = api::missing_search::run(&app.state).await.unwrap();
        assert_eq!(summary.searched, 1, "run {run}");
    }

    let times = search_times(&app.state).await;
    assert!(
        times.contains_key(&format!("episode:{}", episode_ids[1])),
        "episode 2 must get its turn: {times:?}"
    );
    assert!(
        times.contains_key(&format!("episode:{}", episode_ids[2])),
        "episode 3 must get its turn: {times:?}"
    );
    let movie_profile = movie_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(
        times.contains_key(&format!("movie-profile:{}", movie_profile.id)),
        "the wanted movie must get its turn: {times:?}"
    );
    let season_searches = indexer
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=tvsearch"))
                && !request.url.query_pairs().any(|(key, _)| key == "ep")
        })
        .count();
    assert_eq!(
        season_searches, 0,
        "the pack must not be searched while a wanted episode downloads"
    );
}

#[tokio::test]
async fn a_partial_season_grab_stamps_only_the_covered_episode() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_tv_feed_indexer(
        &indexer,
        "Example.Show.S01E01.1080p.WEB-DL.x264-GRP",
        "guid-single-episode",
        5_000_000_000,
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let (_, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let first = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(first.searched, 1);
    assert_eq!(first.grabbed, 1);
    assert_eq!(downloads(&app).await.len(), 1);
    let after_first = search_times(&app.state).await;
    assert_eq!(
        after_first.keys().collect::<Vec<_>>(),
        [&format!("episode:{}", episode_ids[0])],
        "a grabbed single episode must not stamp the rest of the season"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(second.searched, 1);
    let after_second = search_times(&app.state).await;
    assert!(
        after_second.contains_key(&format!("episode:{}", episode_ids[1])),
        "episode 2 keeps its own turn: {after_second:?}"
    );
    assert!(
        !after_second.contains_key(&format!("episode:{}", episode_ids[2])),
        "episode 3 still keeps its own turn: {after_second:?}"
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    let third = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(third.searched, 1);
    let after_third = search_times(&app.state).await;
    assert!(
        after_third.contains_key(&format!("episode:{}", episode_ids[2])),
        "episode 3 gets its own turn: {after_third:?}"
    );
    assert_eq!(downloads(&app).await.len(), 1);
}

#[tokio::test]
async fn an_unlinked_active_episode_blocks_the_season_pack() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_wanted_show_episodes(&app, &[1]).await;
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-unlinked".into(),
            release_title: "Example.Show.S01E01.1080p.WEB-DL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(summary, api::missing_search::SearchSummary::default());
    assert_eq!(downloads(&app).await.len(), 1);
    let tv_requests = indexer
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=tvsearch"))
        })
        .count();
    assert_eq!(
        tv_requests, 0,
        "the unlinked download overlaps the show profile search"
    );
}

#[tokio::test]
async fn a_season_pack_search_runs_once_per_cycle_through_the_season() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    let (_, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let season_count = |requests: Vec<wiremock::Request>| {
        requests
            .into_iter()
            .filter(|request| {
                request
                    .url
                    .query()
                    .is_some_and(|query| query.contains("t=tvsearch"))
                    && !request.url.query_pairs().any(|(key, _)| key == "ep")
            })
            .count()
    };
    for run in 0..3 {
        let summary = api::missing_search::run(&app.state).await.unwrap();
        assert_eq!(summary.searched, if run == 0 { 2 } else { 1 }, "run {run}");
    }
    assert_eq!(
        season_count(indexer.received_requests().await.unwrap()),
        1,
        "one pack search covers the first cycle"
    );
    let first_episode_time = search_times(&app.state)
        .await
        .get(&format!("episode:{}", episode_ids[0]))
        .cloned();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let fourth = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(fourth.searched, 2, "the next cycle searches the pack again");
    assert_eq!(
        season_count(indexer.received_requests().await.unwrap()),
        2,
        "the second cycle searches the pack once"
    );
    assert_ne!(
        search_times(&app.state)
            .await
            .get(&format!("episode:{}", episode_ids[0]))
            .cloned(),
        first_episode_time,
        "the first wanted episode starts the next cycle"
    );
}

#[tokio::test]
async fn automatic_search_skips_an_indexer_with_automatic_search_off() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    seed_wanted_show(&app).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Auto off",
                "url": indexer.uri(),
                "apiKey": KEY,
                "categories": [2000],
                "enableAutomaticSearch": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(
        summary.searched, 3,
        "the movie and both show searches ran with no indexer"
    );
    assert_eq!(summary.grabbed, 0);
    assert!(downloads(&app).await.is_empty());
    assert!(
        indexer
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "an indexer with automatic search off must receive no automatic search request"
    );
}

async fn caps_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "caps")
        })
        .count()
}

#[tokio::test]
async fn one_missing_search_run_reads_caps_once_for_two_movies() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.seed_movie(
        605,
        "tt0234215",
        "The Matrix Reloaded",
        "matrix reloaded",
        Dates::released(),
    )
    .await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(summary.searched, 2);
    assert_eq!(caps_requests(&indexer).await, 1);
}

fn wanted_item<'a>(body: &'a Value, kind: &str, title: &str) -> &'a Value {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == kind && item["title"] == title)
        .unwrap_or_else(|| panic!("no {kind} row for {title}: {body}"))
}

#[tokio::test]
async fn wanted_page_lists_missing_and_below_cutoff_movies_and_episodes() {
    let app = App::new().await;
    app.set_bluray_cutoff(true).await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.seed_movie(
        604,
        "tt0234215",
        "The Matrix Reloaded",
        "matrix reloaded",
        Dates::released(),
    )
    .await;
    app.manage_file(604, 3).await;
    app.seed_movie(
        605,
        "tt0242653",
        "The Matrix Revolutions",
        "matrix revolutions",
        Dates::released(),
    )
    .await;
    app.manage_file(605, 7).await;
    app.seed_movie(
        606,
        "tt10838180",
        "The Matrix Resurrections",
        "matrix resurrections",
        Dates {
            minimum: "released",
            ..Dates::default()
        },
    )
    .await;
    let (show_id, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    let show_profile_id = db::shows::primary_profile(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap()
        .id;
    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(show_profile_id),
            relative_path: "Season 1/Example.Show.S01E01.1080p.WEB-DL.mkv".into(),
            size: 5_000 * MIB as i64,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Example.Show.S01E01.1080p.WEB-DL".into()),
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let mut unaired: episodes::ActiveModel = episodes::Entity::find_by_id(episode_ids[2])
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    unaired.air_date = Set(Some("2999-01-01".into()));
    unaired.air_date_utc = Set(Some("2999-01-01T00:00:00Z".into()));
    unaired.update(&app.state.db).await.unwrap();

    let (status, body) = app.owner(Method::GET, "/api/v1/wanted", None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 4, "{body}");
    let summary: Vec<(&str, &str, &str)> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["kind"].as_str().unwrap(),
                item["title"].as_str().unwrap(),
                item["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("episode", "Example Show", "belowCutoff"),
            ("episode", "Example Show", "missing"),
            ("movie", "The Matrix", "missing"),
            ("movie", "The Matrix Reloaded", "belowCutoff"),
        ],
        "{body}"
    );
    let below_cutoff_episode = &body["items"][0];
    assert_eq!(below_cutoff_episode["episodeId"], episode_ids[0]);
    assert_eq!(below_cutoff_episode["showId"], show_id);
    assert_eq!(below_cutoff_episode["seasonNumber"], 1);
    assert_eq!(below_cutoff_episode["episodeNumber"], 1);
    assert_eq!(below_cutoff_episode["episodeTitle"], "Episode 1");
    assert_eq!(below_cutoff_episode["showProfileId"], show_profile_id);
    assert_eq!(below_cutoff_episode["qualityProfileName"], "Any");
    let matrix = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body["items"][2]["movieId"], matrix.model.id);
    assert_eq!(body["items"][2]["movieProfileId"], matrix.profiles[0].id);
    assert_eq!(body["items"][2]["qualityProfileName"], "Any");
    let reloaded = db::movies::find_movie_by_tmdb_id(&app.state.db, 604)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body["items"][3]["movieId"], reloaded.model.id);
}

#[tokio::test]
async fn wanted_page_pages_on_the_server() {
    let app = App::new().await;
    for (index, title) in ["Alpha", "Beta", "Gamma"].into_iter().enumerate() {
        app.seed_movie(
            700 + index as i32,
            &format!("tt000070{index}"),
            title,
            &title.to_lowercase(),
            Dates::released(),
        )
        .await;
    }

    let (status, first) = app
        .owner(Method::GET, "/api/v1/wanted?page=1&pageSize=2", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["page"], 1);
    assert_eq!(first["pageSize"], 2);
    assert_eq!(first["total"], 3);
    let titles: Vec<&str> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["Alpha", "Beta"]);

    let (status, second) = app
        .owner(Method::GET, "/api/v1/wanted?page=2&pageSize=2", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 3);
    let titles: Vec<&str> = second["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["Gamma"]);

    let (status, beyond) = app
        .owner(Method::GET, "/api/v1/wanted?page=5&pageSize=2", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{beyond}");
    assert!(beyond["items"].as_array().unwrap().is_empty());
    assert_eq!(beyond["total"], 3);

    for path in [
        "/api/v1/wanted?page=0",
        "/api/v1/wanted?pageSize=0",
        "/api/v1/wanted?pageSize=501",
    ] {
        let (status, reply) = app.owner(Method::GET, path, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {reply}");
        assert_eq!(reply["code"], "validation");
    }
}

#[tokio::test]
async fn wanted_search_searches_one_item() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    let (_, wanted) = app.owner(Method::GET, "/api/v1/wanted", None).await;
    let movie = wanted_item(&wanted, "movie", "The Matrix");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({
                "items": [{
                    "kind": "movie",
                    "movieId": movie["movieId"],
                    "movieProfileId": movie["movieProfileId"],
                }]
            })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1);
    assert_eq!(reply["grabbed"], 1);
    assert_eq!(downloads(&app).await.len(), 1);
    let profile = movie_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(
        profile.last_search_at.is_none(),
        "a manual wanted search does not change the scheduled search order"
    );
}

#[tokio::test]
async fn wanted_search_searches_a_selection_of_a_movie_and_an_episode() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 1).await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
        .respond_with(xml(&tv_feed_with_hash(
            "Example.Show.S01E01.1080p.WEB-DL.x264-GRP",
            "example-tv",
            5_000_000_000,
            "bbbbccccddddeeeeffff00001111222233334444",
        )))
        .mount(&indexer)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 2).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let (_, wanted) = app.owner(Method::GET, "/api/v1/wanted", None).await;
    let movie = wanted_item(&wanted, "movie", "The Matrix");
    let episode = wanted_item(&wanted, "episode", "Example Show");
    assert_eq!(episode["episodeId"], episode_id);

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({
                "items": [
                    {
                        "kind": "movie",
                        "movieId": movie["movieId"],
                        "movieProfileId": movie["movieProfileId"],
                    },
                    {
                        "kind": "episode",
                        "episodeId": episode["episodeId"],
                        "showProfileId": episode["showProfileId"],
                    }
                ]
            })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 2);
    assert_eq!(reply["grabbed"], 2);
    assert_eq!(downloads(&app).await.len(), 2);
    let episode = episodes::Entity::find_by_id(episode_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(
        episode.last_search_at.is_none(),
        "a wanted episode search does not record a scheduled search time"
    );
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;
    assert!(
        db::shows::profile_episode_search_times(&app.state.db, &[show_profile_id])
            .await
            .unwrap()
            .is_empty(),
        "a wanted episode search does not record a profile search time"
    );
}

#[tokio::test]
async fn wanted_list_and_search_need_their_permissions() {
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let (_, wanted) = app.owner(Method::GET, "/api/v1/wanted", None).await;
    let movie = wanted_item(&wanted, "movie", "The Matrix");
    let target = json!({
        "items": [{
            "kind": "movie",
            "movieId": movie["movieId"],
            "movieProfileId": movie["movieProfileId"],
        }]
    });

    let reader_role = app.create_role("Reader", &["library:read"]).await;
    let reader = app
        .create_user(
            "reader@example.com",
            json!([{ "roleId": reader_role, "libraryIds": null }]),
        )
        .await;
    let (status, _, list) = app
        .send(Method::GET, "/api/v1/wanted", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, _, denied) = app
        .send(
            Method::POST,
            "/api/v1/wanted/search",
            Some(&reader),
            Some(target.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["requiredPermission"], "search:run");

    let searcher_role = app.create_role("Searcher", &["search:run"]).await;
    let searcher = app
        .create_user(
            "searcher@example.com",
            json!([{ "roleId": searcher_role, "libraryIds": null }]),
        )
        .await;
    let (status, _, denied) = app
        .send(Method::GET, "/api/v1/wanted", Some(&searcher), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["requiredPermission"], "library:read");
    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/v1/wanted/search",
            Some(&searcher),
            Some(target),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1);
}

#[tokio::test]
async fn wanted_search_validates_targets_and_skips_items_no_longer_wanted() {
    let app = App::new().await;
    app.set_bluray_cutoff(true).await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.seed_movie(
        605,
        "tt0242653",
        "The Matrix Revolutions",
        "matrix revolutions",
        Dates::released(),
    )
    .await;
    app.manage_file(605, 7).await;
    let (_, episode_id) = seed_wanted_show(&app).await;
    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let settled = db::movies::find_movie_by_tmdb_id(&app.state.db, 605)
        .await
        .unwrap()
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [{
                "kind": "movie",
                "movieId": movie.model.id,
                "movieProfileId": 999_999,
            }] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [{
                "kind": "movie",
                "movieId": 999_999,
                "movieProfileId": movie.profiles[0].id,
            }] })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [{
                "kind": "episode",
                "episodeId": 999_999,
                "showProfileId": null,
            }] })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [{
                "kind": "episode",
                "episodeId": episode_id,
                "showProfileId": 999_999,
            }] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [{
                "kind": "episode",
                "episodeId": episode_id,
                "showProfileId": null,
            }] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    let target = json!({ "kind": "movie", "movieId": movie.model.id, "movieProfileId": movie.profiles[0].id });
    let settled_target = json!({ "kind": "movie", "movieId": settled.model.id, "movieProfileId": settled.profiles[0].id });
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [settled_target, target, target] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 0);
    assert!(downloads(&app).await.is_empty());
}

#[tokio::test]
async fn wanted_search_skips_unmonitored_movies_and_episodes() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let movie_profile_id = movie.profiles[0].id;
    db::movies::update(
        &app.state.db,
        movie.model.id,
        db::movies::Patch {
            monitored: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    db::shows::set_episode_monitored(&app.state.db, episode_id, false)
        .await
        .unwrap();
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({
                "items": [
                    {
                        "kind": "movie",
                        "movieId": movie.model.id,
                        "movieProfileId": movie_profile_id,
                    },
                    {
                        "kind": "episode",
                        "episodeId": episode_id,
                        "showProfileId": show_profile_id,
                    }
                ]
            })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 0, "{reply}");
    assert_eq!(reply["grabbed"], 0, "{reply}");
    assert!(downloads(&app).await.is_empty());
    assert!(
        indexer
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "unmonitored titles must not search an indexer"
    );
}

#[tokio::test]
async fn wanted_search_skips_items_with_active_downloads() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    app.add_indexer(&indexer).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let movie_profile_id = movie.profiles[0].id;
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id: movie.model.id,
            movie_profile_id: Some(movie_profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-wanted-movie".into(),
            release_title: "The.Matrix.1999.1080p.BluRay.x264-ALPHA".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(show_profile_id),
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-wanted-episode".into(),
            release_title: "Example.Show.S01E01.1080p.WEB-DL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 1000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({
                "items": [
                    {
                        "kind": "movie",
                        "movieId": movie.model.id,
                        "movieProfileId": movie_profile_id,
                    },
                    {
                        "kind": "episode",
                        "episodeId": episode_id,
                        "showProfileId": show_profile_id,
                    }
                ]
            })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 0, "{reply}");
    assert_eq!(reply["grabbed"], 0, "{reply}");
    assert_eq!(
        downloads(&app).await.len(),
        2,
        "only the two active downloads exist"
    );
    assert!(
        indexer
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "an actively downloading item must not search an indexer"
    );
}

#[tokio::test]
async fn wanted_search_skips_duplicate_episode_targets() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_tv_feed_indexer(
        &indexer,
        "Example.Show.S01E01.1080p.WEB-DL.x264-GRP",
        "example-tv",
        5_000_000_000,
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;
    let target = json!({
        "kind": "episode",
        "episodeId": episode_id,
        "showProfileId": show_profile_id,
    });

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": [target.clone(), target] })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 1, "{reply}");
    assert_eq!(downloads(&app).await.len(), 1);
    let episode = episodes::Entity::find_by_id(episode_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(episode.last_search_at.is_none());
    assert!(
        db::shows::profile_episode_search_times(&app.state.db, &[show_profile_id])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn wanted_page_orders_never_searched_before_the_oldest_search_time() {
    let app = App::new().await;
    for (tmdb_id, imdb_id, title, sort) in [
        (701, "tt0000701", "Alpha", "alpha"),
        (702, "tt0000702", "Bravo", "bravo"),
        (703, "tt0000703", "Charlie", "charlie"),
    ] {
        app.seed_movie(tmdb_id, imdb_id, title, sort, Dates::released())
            .await;
    }
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    let alpha = db::movies::find_movie_by_tmdb_id(&app.state.db, 701)
        .await
        .unwrap()
        .unwrap();
    db::movies::mark_profile_searched(&app.state.db, alpha.profiles[0].id, "2021-01-01T00:00:00Z")
        .await
        .unwrap();
    let charlie = db::movies::find_movie_by_tmdb_id(&app.state.db, 703)
        .await
        .unwrap()
        .unwrap();
    db::movies::mark_profile_searched(
        &app.state.db,
        charlie.profiles[0].id,
        "2023-01-01T00:00:00Z",
    )
    .await
    .unwrap();
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;
    db::shows::mark_show_episodes_searched(
        &app.state.db,
        Some(show_profile_id),
        &[episode_id],
        "2022-01-01T00:00:00Z",
    )
    .await
    .unwrap();

    let (status, body) = app.owner(Method::GET, "/api/v1/wanted", None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let order: Vec<(&str, &str)> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["kind"].as_str().unwrap(),
                item["title"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        order,
        vec![
            ("movie", "Bravo"),
            ("movie", "Alpha"),
            ("episode", "Example Show"),
            ("movie", "Charlie"),
        ],
        "{body}"
    );
}

#[tokio::test]
async fn wanted_search_rejects_non_positive_ids() {
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let movie_profile_id = movie.profiles[0].id;
    let show_profile_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()[0]
        .id;
    let invalid = [
        json!({
            "kind": "movie",
            "movieId": 0,
            "movieProfileId": movie_profile_id,
        }),
        json!({
            "kind": "movie",
            "movieId": -1,
            "movieProfileId": movie_profile_id,
        }),
        json!({
            "kind": "movie",
            "movieId": movie.model.id,
            "movieProfileId": 0,
        }),
        json!({
            "kind": "movie",
            "movieId": movie.model.id,
            "movieProfileId": -1,
        }),
        json!({
            "kind": "episode",
            "episodeId": 0,
            "showProfileId": show_profile_id,
        }),
        json!({
            "kind": "episode",
            "episodeId": -1,
            "showProfileId": show_profile_id,
        }),
        json!({
            "kind": "episode",
            "episodeId": episode_id,
            "showProfileId": 0,
        }),
        json!({
            "kind": "episode",
            "episodeId": episode_id,
            "showProfileId": -1,
        }),
    ];

    for item in invalid {
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/wanted/search",
                Some(json!({ "items": [item] })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["code"], "validation", "{reply}");
    }
}

#[tokio::test]
async fn wanted_search_caps_the_selection_at_500_items() {
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let target = json!({
        "kind": "movie",
        "movieId": movie.model.id,
        "movieProfileId": movie.profiles[0].id,
    });
    let too_many: Vec<Value> = (0..501).map(|_| target.clone()).collect();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": too_many })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation", "{reply}");

    db::movies::update(
        &app.state.db,
        movie.model.id,
        db::movies::Patch {
            monitored: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let at_cap: Vec<Value> = (0..500).map(|_| target.clone()).collect();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({ "items": at_cap })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 0, "{reply}");
}

#[tokio::test]
async fn wanted_show_without_profile_lists_and_searches_with_null_profile_id() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_tv_feed_indexer(
        &indexer,
        "Example.Show.S01E01.1080p.WEB-DL.x264-GRP",
        "example-tv-no-profile",
        5_000_000_000,
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let (show_id, episode_id) = seed_wanted_show(&app).await;
    let links = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap();
    let link_ids: Vec<i32> = links.iter().map(|link| link.id).collect();
    db::shows::detach_profiles(&app.state.db, show_id, &link_ids, &[])
        .await
        .unwrap();
    app.add_indexer(&indexer).await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let (status, wanted) = app.owner(Method::GET, "/api/v1/wanted", None).await;
    assert_eq!(status, StatusCode::OK, "{wanted}");
    assert_eq!(wanted["total"], 1, "{wanted}");
    let item = wanted_item(&wanted, "episode", "Example Show");
    assert_eq!(item["episodeId"], episode_id);
    assert!(
        item["showProfileId"].is_null(),
        "a show with no profile uses the default profile: {wanted}"
    );

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/wanted/search",
            Some(json!({
                "items": [{
                    "kind": "episode",
                    "episodeId": episode_id,
                    "showProfileId": null,
                }]
            })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 1, "{reply}");
    assert_eq!(downloads(&app).await.len(), 1);
}

#[expect(
    clippy::too_many_arguments,
    reason = "test helper seeds one ranking outcome"
)]
async fn record_ranking_history(
    app: &App,
    indexer_id: i32,
    quality_id: i32,
    results: bool,
    accepted: bool,
    cutoff: bool,
    searched_at: &str,
    result_at: Option<&str>,
) {
    record_ranking_history_for(
        app,
        db::indexer_ranking::MediaKind::Movie,
        indexer_id,
        quality_id,
        results,
        accepted,
        cutoff,
        searched_at,
        result_at,
    )
    .await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "test helper seeds one ranking outcome"
)]
async fn record_ranking_history_for(
    app: &App,
    media_kind: db::indexer_ranking::MediaKind,
    indexer_id: i32,
    quality_id: i32,
    results: bool,
    accepted: bool,
    cutoff: bool,
    searched_at: &str,
    result_at: Option<&str>,
) {
    for _ in 0..3 {
        db::indexer_ranking::record(
            &app.state.db,
            &db::indexer_ranking::Outcome {
                indexer_id,
                media_kind,
                quality_id,
                result_searches: results,
                accepted_searches: accepted,
                cutoff_searches: cutoff,
                searched_at: searched_at.to_owned(),
                result_at: result_at.map(str::to_owned),
            },
        )
        .await
        .unwrap();
    }
}

async fn clear_backoff(app: &App, indexer_id: i32) {
    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap()
        .model;
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.consecutive_failures = Set(0);
    active.backoff_until = Set(None);
    active.update(&app.state.db).await.unwrap();
}

async fn endpoint_requests(server: &MockServer, endpoint: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == endpoint)
        })
        .count()
}

#[tokio::test]
async fn automatic_search_stops_after_the_best_ranked_group_meets_the_cutoff() {
    let _serial = SERIAL.lock().await;
    let good = MockServer::start().await;
    let bad = MockServer::start().await;
    mount_indexer(&good, 1).await;
    mount_indexer(&bad, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let good_id = app.add_indexer(&good).await;
    let bad_id = app.add_named_indexer(&bad, "Beta").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        good_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;
    record_ranking_history(&app, bad_id, 0, false, false, false, &recent, None).await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&good, "movie").await, 1);
    assert_eq!(endpoint_requests(&bad, "movie").await, 0);
    assert!(
        bad.received_requests().await.unwrap_or_default().is_empty(),
        "the skipped indexer received no request"
    );
}

#[tokio::test]
async fn automatic_search_tries_a_new_indexer_before_a_proven_one() {
    let _serial = SERIAL.lock().await;
    let proven = MockServer::start().await;
    let new = MockServer::start().await;
    mount_indexer(&proven, 0).await;
    mount_indexer(&new, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    app.add_indexer(&new).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&new, "movie").await, 1);
    assert!(
        proven
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the cutoff was met by the new indexer trial"
    );
}

#[tokio::test]
async fn an_indexer_with_no_recent_results_gets_a_test_search() {
    let _serial = SERIAL.lock().await;
    let old = MockServer::start().await;
    let proven = MockServer::start().await;
    mount_indexer(&old, 1).await;
    mount_indexer(&proven, 0).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let old_id = app.add_named_indexer(&old, "Old").await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    record_ranking_history(
        &app,
        old_id,
        0,
        false,
        false,
        false,
        "2020-01-01T00:00:00.000Z",
        None,
    )
    .await;
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&old, "movie").await, 1);
    assert!(
        proven
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the periodic test search ran before the proven indexer"
    );
}

#[tokio::test]
async fn turning_ranking_off_searches_every_indexer() {
    let _serial = SERIAL.lock().await;
    let good = MockServer::start().await;
    let bad = MockServer::start().await;
    mount_indexer(&good, 1).await;
    mount_indexer(&bad, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let good_id = app.add_indexer(&good).await;
    let bad_id = app.add_named_indexer(&bad, "Beta").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        good_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;
    record_ranking_history(&app, bad_id, 0, false, false, false, &recent, None).await;
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "rankAutomaticIndexers": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["rankAutomaticIndexers"], false);

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&good, "movie").await, 1);
    assert_eq!(endpoint_requests(&bad, "movie").await, 1);
}

#[tokio::test]
async fn automatic_search_keeps_part_of_a_query_limit_for_manual_search() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_indexer(&indexer, 2).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Capped",
                "url": indexer.uri(),
                "apiKey": KEY,
                "queryLimit": 2,
                "queryLimitPeriod": "hour",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    api::missing_search::run(&app.state).await.unwrap();
    api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(
        endpoint_requests(&indexer, "movie").await,
        1,
        "automatic searches stop at the reserve"
    );

    let movie = db::movies::find_movie_by_tmdb_id(&app.state.db, 603)
        .await
        .unwrap()
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{}/releases", movie.model.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(
        endpoint_requests(&indexer, "movie").await,
        2,
        "the manual search still uses the reserved slot"
    );
}

#[tokio::test]
async fn a_failing_indexer_does_not_burn_trial_searches() {
    let _serial = SERIAL.lock().await;
    let failing = MockServer::start().await;
    let proven = MockServer::start().await;
    mount_failing_indexer(&failing).await;
    mount_indexer(&proven, 4).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let failing_id = app.add_named_indexer(&failing, "New").await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    for run in 0..4 {
        let summary = api::missing_search::run(&app.state).await.unwrap();
        assert_eq!(summary.searched, 1, "run {run}");
        clear_backoff(&app, failing_id).await;
    }

    assert_eq!(
        endpoint_requests(&failing, "movie").await,
        4,
        "a failing new indexer stays in the first group for every trial search"
    );
    let rows =
        db::indexer_ranking::list_for_media(&app.state.db, db::indexer_ranking::MediaKind::Movie)
            .await
            .unwrap();
    assert!(
        rows.iter().all(|row| row.indexer_id != failing_id),
        "a failed search must not record a ranking outcome: {rows:?}"
    );
}

#[tokio::test]
async fn a_failed_test_search_does_not_advance_last_searched_at() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_failing_indexer(&indexer).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let indexer_id = app.add_named_indexer(&indexer, "Quiet").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    record_ranking_history(
        &app,
        indexer_id,
        0,
        false,
        false,
        false,
        "2020-01-01T00:00:00.000Z",
        None,
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    let rows =
        db::indexer_ranking::list_for_media(&app.state.db, db::indexer_ranking::MediaKind::Movie)
            .await
            .unwrap();
    let row = rows
        .iter()
        .find(|row| row.indexer_id == indexer_id)
        .expect("the quiet indexer ranking row");
    assert_eq!(row.searches, 3, "a failed test search adds no search count");
    assert_eq!(row.last_searched_at, "2020-01-01T00:00:00.000Z");
}

#[tokio::test]
async fn a_new_indexer_leaves_the_first_group_after_three_searches() {
    let _serial = SERIAL.lock().await;
    let new = MockServer::start().await;
    let proven = MockServer::start().await;
    mount_empty_indexer(&new).await;
    mount_indexer(&proven, 4).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    app.add_named_indexer(&new, "New").await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    for run in 0..4 {
        let summary = api::missing_search::run(&app.state).await.unwrap();
        assert_eq!(summary.searched, 1, "run {run}");
    }

    assert_eq!(
        endpoint_requests(&new, "movie").await,
        3,
        "the fourth search leaves the new indexer out of the first group"
    );
    assert_eq!(endpoint_requests(&proven, "movie").await, 4);
}

#[tokio::test]
async fn a_quiet_indexer_test_search_uses_the_seven_day_result_threshold() {
    let _serial = SERIAL.lock().await;
    let old = MockServer::start().await;
    let proven = MockServer::start().await;
    mount_indexer(&old, 1).await;
    mount_empty_indexer(&proven).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let old_id = app.add_named_indexer(&old, "Old").await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let searched = (now - chrono::Duration::days(2))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let result = (now - chrono::Duration::days(8))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        old_id,
        cutoff_quality,
        true,
        true,
        true,
        &searched,
        Some(&result),
    )
    .await;
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &searched,
        Some(&searched),
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&old, "movie").await, 1);
    assert_eq!(endpoint_requests(&proven, "movie").await, 0);
}

#[tokio::test]
async fn a_recent_result_and_the_test_cooldown_keep_a_quiet_indexer_out_of_the_first_group() {
    let _serial = SERIAL.lock().await;
    let six_days = MockServer::start().await;
    let cooling_down = MockServer::start().await;
    let proven = MockServer::start().await;
    mount_empty_indexer(&six_days).await;
    mount_empty_indexer(&cooling_down).await;
    mount_indexer(&proven, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    app.set_bluray_cutoff(false).await;
    let six_days_id = app.add_named_indexer(&six_days, "Six Days").await;
    let cooling_down_id = app.add_named_indexer(&cooling_down, "Cooling").await;
    let proven_id = app.add_named_indexer(&proven, "Proven").await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let stamp = |days: i64| {
        (now + chrono::Duration::days(days))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
    };
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    let old_quality = unseenarr_core::quality::Quality::WebDl1080p.id();
    record_ranking_history(
        &app,
        six_days_id,
        old_quality,
        true,
        true,
        false,
        &stamp(-2),
        Some(&stamp(-6)),
    )
    .await;
    record_ranking_history(
        &app,
        cooling_down_id,
        old_quality,
        true,
        true,
        false,
        &(now - chrono::Duration::hours(12))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
        Some(&stamp(-8)),
    )
    .await;
    let recent = stamp(0);
    record_ranking_history(
        &app,
        proven_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&proven, "movie").await, 1);
    assert_eq!(endpoint_requests(&six_days, "movie").await, 0);
    assert_eq!(endpoint_requests(&cooling_down, "movie").await, 0);
}

#[tokio::test]
async fn a_season_search_keeps_going_when_only_a_single_episode_meets_the_cutoff() {
    let _serial = SERIAL.lock().await;
    let partial = MockServer::start().await;
    let pack = MockServer::start().await;
    mount_tv_feed_indexer_with_hash(
        &partial,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP",
        "guid-partial",
        5_000_000_000,
        "bbbbccccddddeeeeffff00001111222233334444",
    )
    .await;
    mount_tv_feed_indexer_with_hash(
        &pack,
        "Example.Show.S01.1080p.BluRay.x264-PACK",
        "guid-pack",
        15_000_000_000,
        "ccccddddeeeeffff000011112222333344445555",
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    let (_, episode_ids) = seed_wanted_show_episodes(&app, &[1, 2, 3]).await;
    let partial_id = app.add_named_indexer(&partial, "Partial").await;
    let pack_id = app.add_named_indexer(&pack, "Pack").await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history_for(
        &app,
        db::indexer_ranking::MediaKind::Show,
        partial_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;
    record_ranking_history_for(
        &app,
        db::indexer_ranking::MediaKind::Show,
        pack_id,
        0,
        false,
        false,
        false,
        &recent,
        None,
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(summary.grabbed, 1);
    assert_eq!(endpoint_requests(&partial, "tvsearch").await, 1);
    assert_eq!(
        endpoint_requests(&pack, "tvsearch").await,
        1,
        "the season search must query the pack indexer after a partial episode"
    );
    let rows = downloads(&app).await;
    assert_eq!(rows.len(), 1);
    let covered = db::shows::episode_ids_of_downloads(&app.state.db, &[rows[0].id])
        .await
        .unwrap();
    assert_eq!(covered.get(&rows[0].id), Some(&episode_ids));
}

#[tokio::test]
async fn tv_ranking_reads_the_show_table_not_the_movie_table() {
    let _serial = SERIAL.lock().await;
    let movie_high = MockServer::start().await;
    let show_high = MockServer::start().await;
    mount_tv_feed_indexer(
        &movie_high,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP",
        "guid-a",
        5_000_000_000,
    )
    .await;
    mount_tv_feed_indexer(
        &show_high,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP",
        "guid-b",
        5_000_000_000,
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    seed_wanted_show(&app).await;
    let movie_high_id = app.add_named_indexer(&movie_high, "Movie High").await;
    let show_high_id = app.add_named_indexer(&show_high, "Show High").await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let recent = db::now();
    let cutoff_quality = unseenarr_core::quality::Quality::Bluray1080p.id();
    record_ranking_history(
        &app,
        movie_high_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;
    record_ranking_history_for(
        &app,
        db::indexer_ranking::MediaKind::Show,
        movie_high_id,
        0,
        false,
        false,
        false,
        &recent,
        None,
    )
    .await;
    record_ranking_history(&app, show_high_id, 0, true, false, false, &recent, None).await;
    record_ranking_history_for(
        &app,
        db::indexer_ranking::MediaKind::Show,
        show_high_id,
        cutoff_quality,
        true,
        true,
        true,
        &recent,
        Some(&recent),
    )
    .await;

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 1);
    assert_eq!(endpoint_requests(&show_high, "tvsearch").await, 1);
    assert_eq!(endpoint_requests(&movie_high, "tvsearch").await, 0);
}

#[tokio::test]
async fn automatic_grab_keeps_a_grab_limit_slot_for_a_manual_grab() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_movie_feed(
        &indexer,
        &[
            (
                "Alpha.Movie.1999.1080p.BluRay.x264-ALPHA",
                "alpha-movie",
                HASH,
            ),
            (
                "Beta.Movie.1999.1080p.BluRay.x264-BETA",
                "beta-movie",
                "bbbbccccddddeeeeffff00001111222233334444",
            ),
        ],
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 2).await;
    let app = App::new().await;
    app.seed_movie(
        701,
        "tt0000701",
        "Alpha Movie",
        "alpha movie",
        Dates::released(),
    )
    .await;
    app.seed_movie(
        702,
        "tt0000702",
        "Beta Movie",
        "beta movie",
        Dates::released(),
    )
    .await;
    app.set_bluray_cutoff(false).await;
    let indexer_id = app.add_named_indexer(&indexer, "Feed").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "grabLimit": 2, "grabLimitPeriod": "day" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let logs_dir = tempfile::tempdir().unwrap();
    let log_path = logs_dir
        .path()
        .join(api::logs::log_file_name(chrono::Utc::now().date_naive()));
    let summary = {
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber =
            tracing_subscriber::registry().with(api::logs::file_layer(logs_dir.path().to_owned()));
        let _guard = tracing::subscriber::set_default(subscriber);
        api::missing_search::run(&app.state).await.unwrap()
    };

    assert_eq!(summary.searched, 2);
    assert_eq!(
        summary.grabbed, 1,
        "the second automatic grab stops at the reserved share"
    );
    assert_eq!(downloads(&app).await.len(), 1);
    let logs = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        logs.contains(
            "Grab limit for automatic grabs reached (1 of 2 per day usable; 1 kept for manual searches and grabs)"
        ),
        "the automatic grab refusal log keeps the reserve detail: {logs}"
    );

    let beta = db::movies::find_movie_by_tmdb_id(&app.state.db, 702)
        .await
        .unwrap()
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{}/releases", beta.model.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|release| release["accepted"] == true)
        .expect("an accepted beta release")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = downloads(&app).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.movie_id == Some(beta.model.id)));
    client.verify().await;
}

#[tokio::test]
async fn turning_ranking_off_uses_the_whole_capped_query_and_grab_limit() {
    let _serial = SERIAL.lock().await;
    let indexer = MockServer::start().await;
    mount_movie_feed(
        &indexer,
        &[
            (
                "Alpha.Movie.1999.1080p.BluRay.x264-ALPHA",
                "alpha-movie",
                HASH,
            ),
            (
                "Beta.Movie.1999.1080p.BluRay.x264-BETA",
                "beta-movie",
                "bbbbccccddddeeeeffff00001111222233334444",
            ),
        ],
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 2).await;
    let app = App::new().await;
    app.seed_movie(
        701,
        "tt0000701",
        "Alpha Movie",
        "alpha movie",
        Dates::released(),
    )
    .await;
    app.seed_movie(
        702,
        "tt0000702",
        "Beta Movie",
        "beta movie",
        Dates::released(),
    )
    .await;
    app.set_bluray_cutoff(false).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Capped",
                "url": indexer.uri(),
                "apiKey": KEY,
                "queryLimit": 2,
                "queryLimitPeriod": "hour",
                "grabLimit": 2,
                "grabLimitPeriod": "day",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    app.add_client(&client).await;
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "rankAutomaticIndexers": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();

    assert_eq!(summary.searched, 2);
    assert_eq!(summary.grabbed, 2);
    assert_eq!(downloads(&app).await.len(), 2);
    assert_eq!(
        endpoint_requests(&indexer, "movie").await,
        2,
        "ranking off lets automatic searches use the whole query limit"
    );
}

#[tokio::test]
async fn a_missing_movie_is_searched_and_grabbed_through_a_saved_definition() {
    let _serial = SERIAL.lock().await;
    let tracker = MockServer::start().await;
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(
            "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            "1",
            "10 GB",
            "50",
            "2026-11-22T18:30:00Z",
        ),
    )
    .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 1).await;
    let app = App::new().await;
    app.seed_movie(603, "tt0133093", "The Matrix", "matrix", Dates::released())
        .await;
    crate::definition_support::store_definition(
        &app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    crate::definition_support::add_indexer(
        &app.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([5000]),
    )
    .await;
    app.add_client(&client).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(summary.searched, 1);
    assert_eq!(summary.grabbed, 1);
    let rows = downloads(&app).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].release_title,
        "The.Matrix.1999.1080p.BluRay.x264-ALPHA"
    );
    assert_eq!(rows[0].state, "queued");
}
