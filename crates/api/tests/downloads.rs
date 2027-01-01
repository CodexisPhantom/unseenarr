//! Integration tests for the download poller (issue #61). No HTTP router
//! needed: [`api::downloads::Poller`] is driven directly with explicit epoch
//! seconds.

use std::time::Duration;

use api::AppState;
use api::downloads::Poller;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{quality_profiles, root_folders};
use db::movies::{Metadata, NewMovie};
use serde_json::json;
use tempfile::TempDir;
use unseenarr_core::download::DownloadState;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TORRENT_HASH: &str = "8c212779b4abde7c6bc608063a0d008b7e40ce32";
const CATEGORY: &str = "unseenarr";

struct App {
    state: AppState,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        Self { state, _dir: dir }
    }

    async fn seed_movie(&self) -> (i32, i32) {
        let (movie, folder_id, _) = self.seed_movie_with("/movies".into()).await;
        (movie, folder_id)
    }

    async fn seed_movie_in(&self, path: &str) -> (i32, i32) {
        let (movie, _, profile) = self.seed_movie_with(path.into()).await;
        (movie, profile)
    }

    async fn seed_movie_with(&self, path: String) -> (i32, i32, i32) {
        let folder = root_folders::ActiveModel {
            path: Set(path),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let folder_id = folder.id;
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let profile_id = profile.id;
        let movie = db::movies::create(
            &self.state.db,
            NewMovie {
                metadata: Metadata {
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
                root_folder_id: folder_id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile_id],
            &[],
        )
        .await
        .unwrap()
        .model
        .id;
        (movie, folder_id, profile_id)
    }

    async fn qb_client(&self, server_uri: &str, enabled: bool) -> i32 {
        self.qb_client_mapped(server_uri, enabled, None, None).await
    }

    async fn qb_client_mapped(
        &self,
        server_uri: &str,
        enabled: bool,
        remote_path: Option<&str>,
        local_path: Option<&str>,
    ) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "qBit".into(),
                kind: "qbittorrent".into(),
                url: server_uri.into(),
                username: Some("admin".into()),
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new("pw"),
                )),
                api_key: None,
                category: CATEGORY.into(),
                remote_path: remote_path.map(str::to_owned),
                local_path: local_path.map(str::to_owned),
                enabled,
                remove_completed: false,
                priority: 25,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    async fn sab_client(&self, server_uri: &str) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "sab".into(),
                kind: "sabnzbd".into(),
                url: server_uri.into(),
                username: None,
                password: None,
                api_key: Some(db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new("key"),
                )),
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
        .unwrap()
        .model
        .id
    }

    async fn download(&self, movie_id: i32, client_id: Option<i32>, key: &str, state: &str) -> i32 {
        db::downloads::create(
            &self.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: client_id,
                client_download_id: key.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: state.into(),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn download_with_obligation(
        &self,
        movie_id: i32,
        client_id: Option<i32>,
        key: &str,
        state: &str,
        obligation: Option<&SeedObligation>,
    ) -> i32 {
        db::downloads::create_with_client_item_added_flags_and_obligation(
            &self.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: client_id,
                client_download_id: key.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: state.into(),
            },
            false,
            &[],
            obligation,
        )
        .await
        .unwrap()
        .id
    }

    async fn set_seed_obligation_json(&self, id: i32, value: serde_json::Value) {
        let row = db::downloads::find(&self.state.db, id)
            .await
            .unwrap()
            .expect("the download row exists");
        let mut active: db::entities::downloads::ActiveModel = row.into();
        active.seed_obligation = Set(Some(value));
        active.update(&self.state.db).await.unwrap();
    }

    /// The setup quality profile stops at Bluray-1080p (quality 7) and
    /// allows upgrades.
    async fn set_bluray_cutoff(&self) {
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let mut profile: quality_profiles::ActiveModel = profile.into();
        profile.upgrade_allowed = Set(true);
        profile.cutoff_quality_id = Set(7);
        profile.items = Set(json!([
            { "type": "quality", "qualityId": 3, "allowed": true },
            { "type": "quality", "qualityId": 7, "allowed": true }
        ]));
        profile.update(&self.state.db).await.unwrap();
    }

    /// Gives the primary profile a managed file of `quality_id`.
    async fn manage_file(&self, quality_id: i32) {
        let model = db::movies::find_by_tmdb_id(&self.state.db, 603)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::find(&self.state.db, model.id)
            .await
            .unwrap()
            .unwrap();
        let ids = db::movies::adopt_files(
            &self.state.db,
            movie.model.id,
            &[db::movies::NewFile {
                relative_path: "The Matrix (1999)/The.Matrix.1999.1080p.mkv".into(),
                size: 5_000_000_000,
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

    async fn add_indexer(&self, server_uri: &str) {
        self.add_indexer_with_automatic(server_uri, true).await;
    }

    async fn add_indexer_with_automatic(&self, server_uri: &str, enable_automatic_search: bool) {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                tv_categories: serde_json::json!([]),
                name: "Alpha".into(),
                kind: "torznab".into(),
                url: server_uri.into(),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
                priority: 25,
                proxy_id: None,
                minimum_delay_seconds: 0,
                query_limit: 0,
                query_limit_period: "day".into(),
                grab_limit: 0,
                grab_limit_period: "day".into(),
                request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                minimum_seeders: None,
                seed_ratio: None,
                seed_time_minutes: None,
                season_pack_seed_time_minutes: None,
                seed_rule: "both".into(),
                prefer_magnet: true,
                enabled: true,
                enable_rss: true,
                enable_automatic_search,
                enable_interactive_search: true,
                enable_cross_seed: false,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    }

    async fn state_of(&self, id: i32) -> (String, Option<String>, Option<String>) {
        let row = db::downloads::find(&self.state.db, id)
            .await
            .unwrap()
            .unwrap();
        (row.state, row.error, row.completed_at)
    }
}

async fn mount_qb_login(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc123; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .mount(server)
        .await;
}

fn qb_torrent(progress: f64, state: &str) -> serde_json::Value {
    json!([{
        "hash": TORRENT_HASH,
        "name": "The.Matrix.1999.1080p.BluRay",
        "category": CATEGORY,
        "state": state,
        "progress": progress,
        "size": 10_000_000_000_i64,
        "amount_left": 5_000_000_000_i64,
        "dlspeed": 1_000_000,
        "eta": 120,
    }])
}

async fn mount_qb_torrents(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn queued_moves_to_downloading_and_stays_there() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.1, "downloading")).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");

    let mut poller = Poller::new();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");
}

#[tokio::test]
async fn missing_fails_on_the_second_poll() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, json!([])).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "queued");
    assert_eq!(error, None);
    // Not lost yet, so not blocklisted yet.
    assert!(
        db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );

    poller.poll(&app.state, 2000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no longer"));
    // Lost from the client blocklists the release.
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");

    // The failure and the blocklisting are both in the history trail.
    let (failed_rows, failed_total) = db::history::list_page(
        &app.state.db,
        &db::history::Filter {
            movie_id: Some(movie_id),
            event: Some("failed".into()),
            ..Default::default()
        },
        None,
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(failed_total, 1);
    assert_eq!(failed_rows[0].entry.movie_id, Some(movie_id));
    let (_, blocklisted_total) = db::history::list_page(
        &app.state.db,
        &db::history::Filter {
            movie_id: Some(movie_id),
            event: Some("blocklisted".into()),
            ..Default::default()
        },
        None,
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(blocklisted_total, 1);
}

#[tokio::test]
async fn startup_reconcile_fails_missing_on_the_first_poll() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, json!([])).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 1).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no longer"));
}

#[tokio::test]
async fn unreachable_client_keeps_state_and_error() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "downloading");
    assert_eq!(error, None);
}

#[tokio::test]
async fn stalled_download_fails_past_the_limit() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.4, "downloading")).await;
    db::settings::set_i64(&app.state.db, "downloads.stalled_timeout_minutes", 60)
        .await
        .unwrap();

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 0, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");
    poller.poll(&app.state, 3600, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");
    poller.poll(&app.state, 3601, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no progress"));
    // Stalled blocklists the release.
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");
    assert!(blocked[0].reason.contains("no progress"));
}

#[tokio::test]
async fn paused_download_survives_the_stall_limit() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.4, "pausedDL")).await;
    db::settings::set_i64(&app.state.db, "downloads.stalled_timeout_minutes", 60)
        .await
        .unwrap();

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 0, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "paused");
    poller.poll(&app.state, 10_000_000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "paused");
    assert_eq!(error, None);
}

#[tokio::test]
async fn finished_torrent_completes() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(1.0, "uploading")).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, _, completed_at) = app.state_of(id).await;
    assert_eq!(state, "completed");
    assert!(completed_at.is_some());

    let events = db::events::list(&app.state.db).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "download.completed");
    assert_eq!(events[0].actor, "system");
    assert_eq!(events[0].payload["movieId"], json!(movie_id));
    assert_eq!(events[0].dedupe_key, Some(format!("download:{id}")));
}

#[tokio::test]
async fn errored_torrent_fails() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("qBittorrent"));
    // A client error blocklists the release.
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");
    assert!(blocked[0].reason.contains("qBittorrent"));
}

const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");

/// A failed upgrade download for a below-cutoff profile triggers a new
/// search, and its best other release is grabbed (docs/06, `Failed ->
/// Missing`).
#[tokio::test]
async fn a_failed_upgrade_for_a_below_cutoff_profile_is_searched_again() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(JACKETT_CAPS),
        )
        .mount(&server)
        .await;
    // A different hash from the failed download: both rows share the client,
    // and (client, hash) is unique.
    let replacement_hash = "1111222233334444555566667777888899990000";
    let feed = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-ALPHA</title>
      <guid>alpha-bluray</guid>
      <size>10485760000</size>
      <enclosure url="http://alpha.test/dl/bluray" length="10485760000" type="application/x-bittorrent" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{replacement_hash}" />
      <torznab:attr name="infohash" value="{replacement_hash}" />
      <torznab:attr name="seeders" value="50" />
      <torznab:attr name="category" value="2000" />
    </item>
  </channel>
</rss>
"#
    );
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(feed),
        )
        .expect(1)
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    // The fixture movie carries no release dates; `released` availability
    // needs one, or the re-search is skipped as not yet available.
    let mut movie_row: db::entities::movies::ActiveModel =
        db::entities::movies::Entity::find_by_id(movie_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    movie_row.digital_release = Set(Some("2020-01-01".into()));
    movie_row.update(&app.state.db).await.unwrap();
    app.set_bluray_cutoff().await;
    app.manage_file(3).await;
    let client_id = app.qb_client(&server.uri(), true).await;
    app.add_indexer(&server.uri()).await;
    let failed_id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    assert_eq!(app.state_of(failed_id).await.0, "failed");
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "the replacement grab is recorded");
    let replacement = rows.iter().find(|row| row.id != failed_id).unwrap();
    assert_eq!(replacement.state, "queued");
    assert_eq!(
        replacement.release_title,
        "The.Matrix.1999.1080p.BluRay.x264-ALPHA"
    );
    let movie = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        replacement.movie_profile_id,
        Some(movie.profiles[0].id),
        "the replacement serves the below-cutoff profile"
    );
    server.verify().await;
}

#[tokio::test]
async fn a_failed_upgrade_does_not_search_again_while_automation_is_paused() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let mut movie_row: db::entities::movies::ActiveModel =
        db::entities::movies::Entity::find_by_id(movie_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    movie_row.digital_release = Set(Some("2020-01-01".into()));
    movie_row.update(&app.state.db).await.unwrap();
    app.set_bluray_cutoff().await;
    app.manage_file(3).await;
    let client_id = app.qb_client(&server.uri(), true).await;
    app.add_indexer(&server.uri()).await;
    db::settings::set_bool(&app.state.db, "automation.paused", true)
        .await
        .unwrap();
    let failed_id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    assert_eq!(app.state_of(failed_id).await.0, "failed");
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "no replacement search runs while paused");
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=movie"))
        }),
        "the failed-download retry reached the indexer while paused"
    );
    assert_eq!(
        db::settings::get_bool(&app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn disabled_client_is_not_polled() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), false).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "queued");
    assert_eq!(error, None);
}

#[tokio::test]
async fn sabnzbd_history_resolves_finished_jobs() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "queue": { "slots": [] } })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": {
                "noofslots": 3,
                "slots": [
                    {
                        "nzo_id": "SABnzbd_nzo_done",
                        "name": "Movie.2024",
                        "category": CATEGORY,
                        "status": "Completed",
                        "bytes": 1000,
                        "storage": "/downloads/done",
                        "path": "/downloads/done",
                        "fail_message": "",
                    },
                    {
                        "nzo_id": "SABnzbd_nzo_bad",
                        "name": "Movie.2023",
                        "category": CATEGORY,
                        "status": "Failed",
                        "bytes": 1000,
                        "storage": "",
                        "path": "",
                        "fail_message": "Unpacking failed",
                    },
                    {
                        "nzo_id": "SABnzbd_nzo_repair",
                        "name": "Movie.2022",
                        "category": CATEGORY,
                        "status": "Repairing",
                        "bytes": 1000,
                        "storage": "/downloads/repair",
                        "path": "/downloads/repair",
                        "fail_message": "",
                    },
                ],
            },
        })))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.sab_client(&server.uri()).await;
    let done = app
        .download(movie_id, Some(client_id), "SABnzbd_nzo_done", "downloading")
        .await;
    let bad = app
        .download(movie_id, Some(client_id), "SABnzbd_nzo_bad", "downloading")
        .await;
    let repair = app
        .download(
            movie_id,
            Some(client_id),
            "SABnzbd_nzo_repair",
            "downloading",
        )
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, _, completed_at) = app.state_of(done).await;
    assert_eq!(state, "completed");
    assert!(completed_at.is_some());
    let (state, error, _) = app.state_of(bad).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("Unpacking failed"));
    // Post-processing is in progress, not a vanished job.
    let (state, error, _) = app.state_of(repair).await;
    assert_eq!(state, "downloading");
    assert_eq!(error, None);

    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");
    assert_eq!(blocked[0].reason, "Unpacking failed");
}

#[tokio::test]
async fn sabnzbd_history_post_processing_statuses_stay_downloading() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "queue": { "slots": [] } })))
        .mount(&server)
        .await;
    // Every post-processing status named in docs/06-state-machines.md.
    let statuses = [
        "Repairing",
        "Extracting",
        "Verifying",
        "Unpacking",
        "Moving",
    ];
    let slots: Vec<_> = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| {
            json!({
                "nzo_id": format!("SABnzbd_nzo_pp{index}"),
                "name": format!("Movie.{status}"),
                "category": CATEGORY,
                "status": status,
                "bytes": 1000,
                "storage": format!("/downloads/pp{index}"),
                "path": format!("/downloads/pp{index}"),
                "fail_message": "",
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": { "noofslots": slots.len(), "slots": slots },
        })))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.sab_client(&server.uri()).await;
    let mut ids = Vec::new();
    for index in 0..statuses.len() {
        ids.push(
            app.download(
                movie_id,
                Some(client_id),
                &format!("SABnzbd_nzo_pp{index}"),
                "downloading",
            )
            .await,
        );
    }

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    for (id, status) in ids.iter().zip(statuses) {
        let (state, error, _) = app.state_of(*id).await;
        assert_eq!(state, "downloading", "{status}");
        assert_eq!(error, None, "{status}");
    }
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert!(blocked.is_empty());
}

#[tokio::test]
async fn sabnzbd_post_processing_in_queue_does_not_stall() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "queue": { "slots": [{
                "nzo_id": "SABnzbd_nzo_extract",
                "filename": "Movie.2024",
                "cat": CATEGORY,
                "status": "Extracting",
                "percentage": "100",
                "mb": "1024.00",
                "mbleft": "0.00",
            }] },
        })))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.sab_client(&server.uri()).await;
    let id = app
        .download(
            movie_id,
            Some(client_id),
            "SABnzbd_nzo_extract",
            "downloading",
        )
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");
    // Seven hours later with the percentage still at 100 the job is still
    // unpacking, not stalled. Without the post-processing exemption this
    // poll would fail the download past the six hour stall limit.
    poller.poll(&app.state, 1000 + 7 * 3600, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "downloading");
    assert_eq!(error, None);
}

impl App {
    async fn qb_client_remove_completed(&self, server_uri: &str) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "qBit".into(),
                kind: "qbittorrent".into(),
                url: server_uri.into(),
                username: Some("admin".into()),
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new("pw"),
                )),
                api_key: None,
                category: CATEGORY.into(),
                remote_path: None,
                local_path: None,
                enabled: true,
                remove_completed: true,
                priority: 25,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }
}

async fn mount_qb_delete(server: &MockServer, expect_times: u64) {
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(expect_times)
        .mount(server)
        .await;
}

fn completed_torrent(state: &str, ratio: f64, ratio_limit: f64) -> serde_json::Value {
    json!([{
        "hash": TORRENT_HASH,
        "name": "The.Matrix.1999.1080p.BluRay",
        "category": CATEGORY,
        "state": state,
        "progress": 1.0,
        "size": 10_000_000_000_i64,
        "amount_left": 0,
        "dlspeed": 0,
        "eta": 0,
        "ratio": ratio,
        "seeding_time": 3_600,
        "ratio_limit": ratio_limit,
        "seeding_time_limit": -1,
    }])
}

#[tokio::test]
async fn imported_torrent_is_removed_when_seeding_finished() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "imported");
    server.verify().await;
}

#[tokio::test]
async fn imported_torrent_still_seeding_is_not_removed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stalledUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
}

#[tokio::test]
async fn imported_torrent_is_not_removed_when_option_off() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
}

#[tokio::test]
async fn imported_torrent_with_limit_not_reached_is_not_removed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 0.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
}

// qBittorrent seeding time limits are minutes. 3,600 seconds seeded is below a 1,440 minute limit.
#[tokio::test]
async fn imported_torrent_with_time_limit_in_minutes_not_reached_is_not_removed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut torrent = completed_torrent("stoppedUP", 0.1, -1.0);
    torrent[0]["seeding_time_limit"] = json!(1_440);
    mount_qb_torrents(&server, torrent).await;
    mount_qb_delete(&server, 0).await;
    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;
    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn remove_completed_keeps_a_torrent_with_an_open_obligation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let id = app
        .download_with_obligation(
            movie_id,
            Some(client_id),
            TORRENT_HASH,
            "imported",
            Some(&obligation),
        )
        .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "imported");
    server.verify().await;
}

#[tokio::test]
async fn remove_completed_deletes_when_the_either_rule_is_met_by_ratio() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(86_400), SeedRule::Either).expect("obligation");
    app.download_with_obligation(
        movie_id,
        Some(client_id),
        TORRENT_HASH,
        "imported",
        Some(&obligation),
    )
    .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn remove_completed_deletes_when_both_minimums_are_met() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut torrent = completed_torrent("stoppedUP", 1.5, 1.0);
    torrent[0]["seeding_time"] = json!(7_200);
    mount_qb_torrents(&server, torrent).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    app.download_with_obligation(
        movie_id,
        Some(client_id),
        TORRENT_HASH,
        "imported",
        Some(&obligation),
    )
    .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn remove_completed_deletes_when_the_either_rule_is_met_by_time() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut torrent = completed_torrent("stoppedUP", 0.5, -1.0);
    torrent[0]["seeding_time"] = json!(3_600);
    torrent[0]["seeding_time_limit"] = json!(60);
    mount_qb_torrents(&server, torrent).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(3_600), SeedRule::Either).expect("obligation");
    app.download_with_obligation(
        movie_id,
        Some(client_id),
        TORRENT_HASH,
        "imported",
        Some(&obligation),
    )
    .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn remove_completed_keeps_a_torrent_with_an_unreadable_obligation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("stoppedUP", 1.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;
    app.set_seed_obligation_json(id, json!({ "minimumRatio": "1.5" }))
        .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_completed_keeps_a_torrent_when_a_second_row_imports_with_an_obligation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(completed_torrent("stoppedUP", 1.5, 1.0))
                .set_delay(Duration::from_millis(400)),
        )
        .mount(&server)
        .await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;
    let obligation =
        SeedObligation::new(Some(2.0), Some(7_200), SeedRule::Both).expect("obligation");

    let mut poller = Poller::new();
    let finish_import = async {
        loop {
            let seen = server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .any(|request| request.url.path() == "/api/v2/torrents/info");
            if seen {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let second = db::downloads::create_with_client_item_added_flags_and_obligation(
            &app.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: Some(client_id),
                client_download_id: TORRENT_HASH.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "importing".into(),
            },
            false,
            &[],
            Some(&obligation),
        )
        .await
        .unwrap()
        .id;
        db::downloads::advance(&app.state.db, second, DownloadState::Imported, None)
            .await
            .unwrap()
            .expect("importing -> imported moves");
        second
    };
    let (polled, second) = tokio::join!(poller.poll(&app.state, 1000, 2), finish_import);
    polled.unwrap();
    assert_eq!(app.state_of(second).await.0, "imported");
    server.verify().await;
}

#[tokio::test]
async fn paused_missing_download_steps_through_downloading_to_failed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, json!([])).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "paused")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "paused");

    let mut poller = Poller::new();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "downloading");
    assert_eq!(error, None);

    let mut poller = Poller::new();
    poller.poll(&app.state, 3000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no longer"));
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
}

#[tokio::test]
async fn stall_clock_survives_a_new_poller() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.4, "downloading")).await;
    db::settings::set_i64(&app.state.db, "downloads.stalled_timeout_minutes", 60)
        .await
        .unwrap();

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 0, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");

    let mut restarted = Poller::new();
    restarted.poll(&app.state, 3601, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no progress"));
}

#[tokio::test]
async fn missing_polls_survive_a_new_poller() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, json!([])).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "queued");

    let mut restarted = Poller::new();
    restarted.poll(&app.state, 2000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("no longer"));
}

#[tokio::test]
async fn three_unreachable_polls_mark_the_client_unhealthy_and_a_reachable_poll_clears_it() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    for now in [1000, 2000, 3000] {
        poller.poll(&app.state, now, 2).await.unwrap();
    }
    let client = db::download_clients::find(&app.state.db, client_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(client.model.unreachable_polls, 3);
    assert_eq!(app.state_of(id).await.0, "downloading");

    server.reset().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.4, "downloading")).await;
    poller.poll(&app.state, 4000, 2).await.unwrap();
    let client = db::download_clients::find(&app.state.db, client_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(client.model.unreachable_polls, 0);
}

#[tokio::test]
async fn failed_download_is_removed_from_client_when_blocklisted() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "failed");
    server.verify().await;
}

#[tokio::test]
async fn qbittorrent_5_2_password_login() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(204)
                .insert_header("set-cookie", "QBT_SID_8080=abc123; HttpOnly; path=/"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(header("cookie", "QBT_SID_8080=abc123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(qb_torrent(0.1, "downloading")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(200)
        .mount(&server)
        .await;
    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;
    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(id).await.0, "downloading");
}

#[tokio::test]
async fn failed_download_is_removed_from_sabnzbd_when_blocklisted() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .and(query_param("cat", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "queue": { "slots": [] } })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "history"))
        .and(query_param("cat", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": {
                "noofslots": 1,
                "slots": [{
                    "nzo_id": "SABnzbd_nzo_bad",
                    "name": "The.Matrix.1999.1080p.BluRay",
                    "category": CATEGORY,
                    "status": "Failed",
                    "bytes": 1000,
                    "storage": "",
                    "path": "",
                    "fail_message": "Unpacking failed",
                }],
            },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "history"))
        .and(query_param("name", "delete"))
        .and(query_param("value", "SABnzbd_nzo_bad"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": true})))
        .expect(1)
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.sab_client(&server.uri()).await;
    let id = app
        .download(movie_id, Some(client_id), "SABnzbd_nzo_bad", "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let (state, error, _) = app.state_of(id).await;
    assert_eq!(state, "failed");
    assert!(error.unwrap().contains("Unpacking failed"));
    server.verify().await;
}

#[tokio::test]
async fn content_path_follows_the_move_out_of_the_incomplete_folder() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut first = qb_torrent(0.5, "downloading");
    first[0]["content_path"] = json!("/data/incomplete/The.Matrix.mkv");
    let mut second = qb_torrent(1.0, "uploading");
    second[0]["content_path"] = json!("/data/torrents/The.Matrix.mkv");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_qb_torrents(&server, second).await;
    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 1005, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "completed");
    assert_eq!(
        row.content_path.as_deref(),
        Some("/data/torrents/The.Matrix.mkv")
    );
}

#[tokio::test]
async fn a_client_answer_without_a_path_keeps_the_stored_content_path() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut first = qb_torrent(0.5, "downloading");
    first[0]["content_path"] = json!("/data/incomplete/The.Matrix.mkv");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_qb_torrents(&server, qb_torrent(0.6, "downloading")).await;
    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 1005, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "downloading");
    assert_eq!(
        row.content_path.as_deref(),
        Some("/data/incomplete/The.Matrix.mkv")
    );
}

#[tokio::test]
async fn a_move_past_the_stall_limit_is_not_failed_and_then_completes() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut moving = qb_torrent(1.0, "moving");
    moving[0]["content_path"] = json!("/data/incomplete/The.Matrix.mkv");
    let mut uploading = qb_torrent(1.0, "uploading");
    uploading[0]["content_path"] = json!("/data/torrents/The.Matrix.mkv");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(moving))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    mount_qb_torrents(&server, uploading).await;
    mount_qb_delete(&server, 0).await;
    db::settings::set_i64(&app.state.db, "downloads.stalled_timeout_minutes", 60)
        .await
        .unwrap();

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 0, 2).await.unwrap();
    poller.poll(&app.state, 7 * 3600, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "downloading");
    assert_eq!(row.error, None);
    assert!(
        db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );

    poller.poll(&app.state, 8 * 3600, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "completed");
    assert_eq!(
        row.content_path.as_deref(),
        Some("/data/torrents/The.Matrix.mkv")
    );
    server.verify().await;
}

#[tokio::test]
async fn a_checking_torrent_stays_downloading_without_stalling_or_completing() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut checking = qb_torrent(1.0, "checkingUP");
    checking[0]["content_path"] = json!("/data/incomplete/The.Matrix.mkv");
    mount_qb_torrents(&server, checking).await;
    mount_qb_delete(&server, 0).await;
    db::settings::set_i64(&app.state.db, "downloads.stalled_timeout_minutes", 60)
        .await
        .unwrap();

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 0, 2).await.unwrap();
    poller.poll(&app.state, 7 * 3600, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "downloading");
    assert_eq!(row.error, None);
    assert!(
        db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
    server.verify().await;
}

#[tokio::test]
async fn an_import_after_a_move_out_of_the_incomplete_folder_imports() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let incomplete = downloads.path().join("incomplete");
    let complete = downloads.path().join("complete");
    std::fs::create_dir_all(&incomplete).unwrap();
    std::fs::create_dir_all(&complete).unwrap();
    let release = "The.Matrix.1999.1080p.BluRay.mkv";
    let old_path = incomplete.join(release);
    let new_path = complete.join(release);
    std::fs::write(&old_path, b"movie").unwrap();

    let mut first = qb_torrent(0.5, "downloading");
    first[0]["content_path"] = json!(old_path.to_string_lossy());
    let mut second = qb_torrent(1.0, "uploading");
    second[0]["content_path"] = json!(new_path.to_string_lossy());
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_qb_torrents(&server, second).await;

    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: TORRENT_HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    std::fs::rename(&old_path, &new_path).unwrap();
    poller.poll(&app.state, 1005, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "completed");
    assert_eq!(
        row.content_path.as_deref(),
        Some(new_path.to_string_lossy().as_ref())
    );

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "imported");
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    let imported = library.path().join("The Matrix (1999)").join(release);
    assert!(
        imported.exists(),
        "the imported file is missing at {}",
        imported.display()
    );
    assert_eq!(std::fs::read(&imported).unwrap(), b"movie");
}

#[tokio::test]
async fn an_import_after_a_move_uses_the_remote_path_mapping() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let incomplete = downloads.path().join("incomplete");
    let complete = downloads.path().join("complete");
    std::fs::create_dir_all(&incomplete).unwrap();
    std::fs::create_dir_all(&complete).unwrap();
    let release = "The.Matrix.1999.1080p.BluRay.mkv";
    let old_path = incomplete.join(release);
    let new_path = complete.join(release);
    std::fs::write(&old_path, b"movie").unwrap();
    let remote_old = format!("/downloads/incomplete/{release}");
    let remote_new = format!("/downloads/complete/{release}");

    let mut first = qb_torrent(0.5, "downloading");
    first[0]["content_path"] = json!(remote_old);
    let mut second = qb_torrent(1.0, "uploading");
    second[0]["content_path"] = json!(remote_new);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_qb_torrents(&server, second).await;

    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let local = downloads.path().to_string_lossy().to_string();
    let client_id = app
        .qb_client_mapped(&server.uri(), true, Some("/downloads"), Some(&local))
        .await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: TORRENT_HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    std::fs::rename(&old_path, &new_path).unwrap();
    poller.poll(&app.state, 1005, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "completed");
    assert_eq!(row.content_path.as_deref(), Some(remote_new.as_str()));

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "imported");
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    let imported = library.path().join("The Matrix (1999)").join(release);
    assert!(
        imported.exists(),
        "the mapped imported file is missing at {}",
        imported.display()
    );
}

#[tokio::test]
async fn a_completed_download_without_a_path_gets_the_client_path() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut torrent = qb_torrent(1.0, "uploading");
    torrent[0]["content_path"] = json!("/data/torrents/The.Matrix.mkv");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(torrent))
        .expect(1)
        .mount(&server)
        .await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "completed")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 1005, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "completed");
    assert_eq!(
        row.content_path.as_deref(),
        Some("/data/torrents/The.Matrix.mkv")
    );
    server.verify().await;
}

#[tokio::test]
async fn a_padded_content_path_is_stored_trimmed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut torrent = qb_torrent(0.5, "downloading");
    torrent[0]["content_path"] = json!("  /data/incomplete/The.Matrix.mkv  ");
    mount_qb_torrents(&server, torrent).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.content_path.as_deref(),
        Some("/data/incomplete/The.Matrix.mkv")
    );
}

#[tokio::test]
async fn failed_download_cleanup_leaves_a_torrent_with_an_open_obligation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("error", 1.5, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let active = app
        .download_with_obligation(
            movie_id,
            Some(client_id),
            TORRENT_HASH,
            "downloading",
            Some(&obligation),
        )
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(active).await.0, "failed");
    server.verify().await;
}

#[tokio::test]
async fn failed_download_cleanup_leaves_a_torrent_with_an_unreadable_obligation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, completed_torrent("missingFiles", 1.0, 1.0)).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let active = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "downloading")
        .await;
    app.set_seed_obligation_json(active, json!({ "minimumRatio": 1.5, "rule": "later" }))
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(active).await.0, "failed");
    server.verify().await;
}

#[tokio::test]
async fn failed_download_cleanup_leaves_a_torrent_shared_with_an_imported_download() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let imported = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;
    let active = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(active).await.0, "failed");
    assert_eq!(app.state_of(imported).await.0, "imported");
    server.verify().await;
}

#[tokio::test]
async fn failed_download_cleanup_removes_a_new_torrent_after_an_old_imported_row() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    mount_qb_delete(&server, 1).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client(&server.uri(), true).await;
    let imported = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;
    let active = db::downloads::create_with_client_item_added(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: TORRENT_HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "queued".into(),
        },
        true,
    )
    .await
    .unwrap();

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    assert_eq!(app.state_of(active.id).await.0, "failed");
    assert_eq!(app.state_of(imported).await.0, "imported");
    server.verify().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_completed_skips_a_torrent_regrabbed_before_the_delete() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(completed_torrent("stoppedUP", 1.5, 1.0))
                .set_delay(std::time::Duration::from_millis(400)),
        )
        .mount(&server)
        .await;
    mount_qb_delete(&server, 0).await;

    let (movie_id, _) = app.seed_movie().await;
    let client_id = app.qb_client_remove_completed(&server.uri()).await;
    app.download(movie_id, Some(client_id), TORRENT_HASH, "imported")
        .await;

    let mut poller = Poller::new();
    let insert_active = async {
        loop {
            let seen = server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .any(|request| request.url.path() == "/api/v2/torrents/info");
            if seen {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        db::downloads::create(
            &app.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: Some(client_id),
                client_download_id: TORRENT_HASH.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
    };
    let (polled, ()) = tokio::join!(poller.poll(&app.state, 1000, 2), insert_active);
    polled.unwrap();
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    server.verify().await;
}

#[tokio::test]
async fn a_failed_download_does_not_search_an_indexer_with_automatic_search_off() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, qb_torrent(0.2, "error")).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    for parameter in ["caps", "movie"] {
        Mock::given(method("GET"))
            .and(query_param("t", parameter))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
    }

    let (movie_id, _) = app.seed_movie().await;
    let mut movie_row: db::entities::movies::ActiveModel =
        db::entities::movies::Entity::find_by_id(movie_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    movie_row.digital_release = Set(Some("2020-01-01".into()));
    movie_row.update(&app.state.db).await.unwrap();
    app.set_bluray_cutoff().await;
    app.manage_file(3).await;
    let client_id = app.qb_client(&server.uri(), true).await;
    app.add_indexer_with_automatic(&server.uri(), false).await;
    let failed_id = app
        .download(movie_id, Some(client_id), TORRENT_HASH, "queued")
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    assert_eq!(app.state_of(failed_id).await.0, "failed");
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "no replacement search runs");
    let requests = server.received_requests().await.unwrap_or_default();
    assert!(
        !requests.iter().any(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=movie") || query.contains("t=caps"))
        }),
        "the failed-download retry counts as automatic search and must skip the indexer"
    );
    server.verify().await;
}
