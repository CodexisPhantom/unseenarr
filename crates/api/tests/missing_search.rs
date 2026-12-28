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

    async fn add_indexer(&self, server: &MockServer) {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({ "name": "Alpha", "url": server.uri(), "apiKey": KEY })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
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

fn tv_feed(title: &str, guid: &str, size: u64) -> String {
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
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}&amp;dn=x" />
    </item>
  </channel>
</rss>
"#
    )
}

async fn mount_tv_feed_indexer(server: &MockServer, title: &str, guid: &str, size: u64) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
        .respond_with(xml(&tv_feed(title, guid, size)))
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
