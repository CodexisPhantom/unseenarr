//! Cross-seeding completed downloads (issue #746).

use std::path::PathBuf;
use std::time::Duration;

use api::AppState;
use api::downloads::Poller;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{indexers, movie_files, quality_profiles, root_folders};
use db::movies::{Metadata, NewMovie};
use serde_json::{Value, json};
use tempfile::TempDir;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{body_string_contains, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CATEGORY: &str = "unseenarr";
const SOURCE_HASH: &str = "1111111111111111111111111111111111111111";
const TARGET_HASH: &str = "a805d0e7b651acc7a53443c25e96ca80e1c41e30";
const V1_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");
const MULTI_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/multi_v1.torrent");
const MULTI_HASH: &str = "ba1f111bd41514f0ba7eb6353e1b6775d08d30e6";
const CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");

struct Fixture {
    state: AppState,
    dir: TempDir,
    movie_id: i32,
    source_content: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        Self::new_with_source("Matrixtest").await
    }

    async fn new_with_source(source_name: &str) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let movies = dir.path().join("movies");
        std::fs::create_dir_all(&movies).unwrap();
        let folder = root_folders::ActiveModel {
            path: Set(movies.to_string_lossy().into_owned()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&state.db)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::create(
            &state.db,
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
        let release = dir
            .path()
            .join("downloads")
            .join("The.Matrix.1999.1080p.BluRay.x264-GRP");
        std::fs::create_dir_all(&release).unwrap();
        let source_content = release.join(source_name);
        std::fs::write(&source_content, vec![0u8; 12_345]).unwrap();
        Self {
            state,
            dir,
            movie_id: movie.model.id,
            source_content,
        }
    }

    async fn add_client(&self, uri: &str, remove_completed: bool) -> i32 {
        self.add_client_mapped(uri, remove_completed, None, None)
            .await
    }

    async fn add_client_mapped(
        &self,
        uri: &str,
        remove_completed: bool,
        remote_path: Option<&str>,
        local_path: Option<&str>,
    ) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "qBit".into(),
                kind: "qbittorrent".into(),
                url: uri.into(),
                username: Some("admin".into()),
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new("pw"),
                )),
                api_key: None,
                category: CATEGORY.into(),
                remote_path: remote_path.map(str::to_owned),
                local_path: local_path.map(str::to_owned),
                enabled: true,
                remove_completed,
                priority: 25,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    async fn add_source_download(
        &self,
        client_id: i32,
        indexer_id: Option<i32>,
        state: &str,
    ) -> i32 {
        let completed_at = (state == "completed").then(db::now);
        self.add_source_with(
            client_id,
            indexer_id,
            SOURCE_HASH,
            state,
            completed_at.as_deref(),
            12_345,
        )
        .await
    }

    async fn add_source_with(
        &self,
        client_id: i32,
        indexer_id: Option<i32>,
        hash: &str,
        state: &str,
        completed_at: Option<&str>,
        size: i64,
    ) -> i32 {
        let row = db::downloads::create(
            &self.state.db,
            NewDownload {
                movie_id: self.movie_id,
                movie_profile_id: None,
                indexer_id,
                download_client_id: Some(client_id),
                client_download_id: hash.into(),
                release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
                quality_id: 7,
                custom_format_score: 0,
                size,
                state: state.into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(
            &self.state.db,
            row.id,
            &self.source_content.to_string_lossy(),
        )
        .await
        .unwrap();
        if let Some(completed_at) = completed_at {
            let mut active: db::entities::downloads::ActiveModel = row.clone().into();
            active.completed_at = Set(Some(completed_at.to_owned()));
            active.update(&self.state.db).await.unwrap();
        }
        row.id
    }

    async fn add_definition_indexer(
        &self,
        server: &MockServer,
        name: &str,
        definition_id: &str,
    ) -> i32 {
        let created = db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: name.into(),
                kind: "cardigann".into(),
                url: server.uri(),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("")),
                categories: json!([2000]),
                tv_categories: json!([]),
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
                definition_id: None,
                settings: serde_json::json!({}),
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: true,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
        let id = created.model.id;
        let mut active: indexers::ActiveModel = created.model.into();
        active.definition_id = Set(Some(definition_id.to_owned()));
        active.update(&self.state.db).await.unwrap();
        id
    }

    async fn add_indexer(&self, uri: &str, name: &str, enable_cross_seed: bool) -> i32 {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: name.into(),
                kind: "torznab".into(),
                url: format!("{uri}/api"),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([2000]),
                tv_categories: json!([]),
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
                definition_id: None,
                settings: serde_json::json!({}),
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    fn source_torrent(&self, progress: f64) -> Value {
        self.source_torrent_for(SOURCE_HASH, 12_345, progress)
    }

    fn source_torrent_for(&self, hash: &str, size: i64, progress: f64) -> Value {
        let content = self.source_content.to_string_lossy().into_owned();
        let save = self
            .source_content
            .parent()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        json!([{
            "hash": hash,
            "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
            "category": CATEGORY,
            "state": "uploading",
            "progress": progress,
            "size": size,
            "ratio": 0.0,
            "seeding_time": 0,
            "save_path": save,
            "content_path": content,
        }])
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

/// Title, GUID, size, download URL and info hash of one feed item.
type FeedItem<'a> = (&'a str, &'a str, u64, Option<&'a str>, Option<&'a str>);

fn feed(items: &[FeedItem<'_>]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Test</title>
"#,
    );
    for (title, guid, size, url, hash) in items {
        body.push_str(&format!(
            "<item><title>{title}</title><guid>{guid}</guid><size>{size}</size>"
        ));
        if let Some(url) = url {
            body.push_str(&format!(
                r#"<enclosure url="{url}" length="{size}" type="application/x-bittorrent"/>"#
            ));
        }
        if let Some(hash) = hash {
            body.push_str(&format!(
                r#"<torznab:attr name="infohash" value="{hash}"/>"#
            ));
        }
        body.push_str(
            r#"<torznab:attr name="seeders" value="10"/><torznab:attr name="peers" value="12"/><torznab:attr name="category" value="2000"/></item>"#,
        );
    }
    body.push_str("</channel></rss>");
    body
}

async fn mount_search(server: &MockServer, feed_body: &str) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(feed_body))
        .mount(server)
        .await;
}

async fn mount_tracker_file(server: &MockServer, body: Vec<u8>, calls: u64) {
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/x-bittorrent"))
        .expect(calls)
        .mount(server)
        .await;
}

async fn mount_qb_base(server: &MockServer) {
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
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.3"))
        .mount(server)
        .await;
}

async fn qb_info_responses(server: &MockServer, responses: &[Value]) {
    if let Some(first) = responses.first() {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param_is_missing("category"))
            .respond_with(ResponseTemplate::new(200).set_body_json(first.clone()))
            .mount(server)
            .await;
    }
    for (index, body) in responses.iter().enumerate() {
        let mock = Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", CATEGORY))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()));
        let mock = if index + 1 < responses.len() {
            mock.up_to_n_times(1)
        } else {
            mock
        };
        mock.mount(server).await;
    }
}

fn target_torrent(state: &str, progress: f64) -> Value {
    target_torrent_with(TARGET_HASH, 12_345, state, progress)
}

fn target_torrent_with(hash: &str, size: i64, state: &str, progress: f64) -> Value {
    json!([{
        "hash": hash,
        "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
        "category": CATEGORY,
        "state": state,
        "progress": progress,
        "size": size,
        "ratio": 0.0,
        "seeding_time": 0,
        "save_path": "/downloads",
        "content_path": "/downloads/Matrixtest",
    }])
}

fn source_torrent_raw(
    hash: &str,
    size: i64,
    content_path: &str,
    save_path: &str,
    progress: f64,
) -> Value {
    json!([{
        "hash": hash,
        "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
        "category": CATEGORY,
        "state": "uploading",
        "progress": progress,
        "size": size,
        "ratio": 0.0,
        "seeding_time": 0,
        "save_path": save_path,
        "content_path": content_path,
    }])
}

fn source_and_target(state: &str, progress: f64) -> Value {
    let mut list = json!([{
        "hash": SOURCE_HASH,
        "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
        "category": CATEGORY,
        "state": "uploading",
        "progress": 1.0,
        "size": 12_345_i64,
        "ratio": 0.0,
        "seeding_time": 0,
        "save_path": "/downloads",
        "content_path": "/downloads/Matrixtest",
    }]);
    let mut target = target_torrent(state, progress);
    let target_obj = target.as_array_mut().unwrap().remove(0);
    list.as_array_mut().unwrap().push(target_obj);
    list
}

async fn mount_qb_add(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/recheck"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_qb_start(server: &MockServer, calls: u64) {
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/start"))
        .respond_with(ResponseTemplate::new(200))
        .expect(calls)
        .mount(server)
        .await;
}

fn empty_rss_feed() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Test</title></channel></rss>"#
        .to_owned()
}

fn rss_release(title: &str, guid: &str, url: &str) -> unseenarr_core::indexer::IndexerRelease {
    unseenarr_core::indexer::IndexerRelease {
        protocol: unseenarr_core::scoring::Protocol::Torrent,
        title: title.into(),
        guid: guid.into(),
        size: Some(12_345),
        download_url: Some(url.into()),
        magnet_url: None,
        info_hash: None,
        seeders: Some(10),
        peers: Some(12),
        published: None,
        usenet_date: None,
        categories: vec![2000],
        grabs: None,
        imdb_id: None,
        tmdb_id: None,
        files: None,
        poster: None,
        group: None,
        password_protected: None,
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
    }
}

#[tokio::test]
async fn a_completed_download_is_cross_seeded_without_an_import_or_library_change() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    let library_file = fixture
        .dir
        .path()
        .join("movies")
        .join("The Matrix (1999)")
        .join("movie.mkv");
    std::fs::create_dir_all(library_file.parent().unwrap()).unwrap();
    std::fs::write(&library_file, b"library bytes").unwrap();
    let library_before = std::fs::read(&library_file).unwrap();

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    assert_eq!(rows[0].match_kind.as_deref(), Some("exact"));
    assert_eq!(rows[0].source_download_id, Some(source_id));
    assert_eq!(rows[0].target_info_hash.as_deref(), Some(TARGET_HASH));
    assert_eq!(
        rows[0].target_save_path.as_deref(),
        Some(
            fixture
                .source_content
                .parent()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        )
    );
    // One download row and no library file row or file change.
    assert_eq!(
        db::entities::downloads::Entity::find()
            .all(&fixture.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        movie_files::Entity::find()
            .all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read(&library_file).unwrap(), library_before);
    // The target release file was fetched once, and the add carried the
    // source folder and NoSubfolder layout.
    tracker.verify().await;
    qb.verify().await;
    let requests = qb.received_requests().await.unwrap();
    let add = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/torrents/add")
        .expect("add call");
    let body = String::from_utf8_lossy(&add.body);
    assert!(body.contains("NoSubfolder"), "{body}");
    assert!(body.contains("cross-seed"), "{body}");
    assert!(
        body.contains(
            fixture
                .source_content
                .parent()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        ),
        "{body}"
    );

    // Running again remembers the checked release and does not fetch it again.
    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    api::cross_seed::run(&fixture.state).await.unwrap();
    assert_eq!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    tracker.verify().await;
}

#[tokio::test]
async fn a_torrent_below_full_after_the_recheck_never_starts() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 0).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 0.75),
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "incomplete");
    assert!(
        rows[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("75%")),
        "{:?}",
        rows[0].reason
    );
    assert!(
        qb.received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.url.path() != "/api/v2/torrents/start"),
        "an incomplete torrent must never be started"
    );
    qb.verify().await;
}

#[tokio::test]
async fn cross_seeding_is_off_by_default_and_per_indexer() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    fixture
        .add_indexer(&tracker.uri(), "NoCrossSeed", false)
        .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    api::cross_seed::run(&fixture.state).await.unwrap();

    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
    assert!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_restart_between_added_stopped_and_recheck_only_starts_a_complete_torrent() {
    for (progress, expected_state, starts) in [(1.0, "seeding", 1), (0.75, "incomplete", 0)] {
        let fixture = Fixture::new().await;
        let tracker = MockServer::start().await;
        let qb = MockServer::start().await;
        mount_qb_base(&qb).await;
        mount_qb_start(&qb, starts).await;
        let client_id = fixture.add_client(&qb.uri(), false).await;
        let source_id = fixture
            .add_source_download(client_id, None, "completed")
            .await;
        let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
        let row = db::cross_seeds::insert_checked(
            &fixture.state.db,
            db::cross_seeds::NewCrossSeed {
                download_client_id: Some(client_id),
                source_download_id: Some(source_id),
                source_indexer_id: None,
                target_indexer_id: Some(target_id),
                source_hash: SOURCE_HASH.into(),
                source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
                target_indexer_name: "Target".into(),
                target_guid: "target-guid".into(),
                target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
                target_info_hash: Some(TARGET_HASH.into()),
                target_save_path: Some("/downloads".into()),
                match_kind: Some("exact".into()),
                state: "adding".into(),
                reason: None,
                seed_obligation: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&qb)
            .await;
        qb_info_responses(
            &qb,
            &[
                target_torrent("pausedUP", progress),
                target_torrent("checkingUP", progress),
                target_torrent("pausedUP", progress),
            ],
        )
        .await;

        api::cross_seed::resume_pending(&fixture.state)
            .await
            .unwrap();

        let saved =
            db::cross_seeds::list_for_source(&fixture.state.db, Some(client_id), SOURCE_HASH)
                .await
                .unwrap();
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert_eq!(saved[0].id, row.id);
        assert_eq!(saved[0].state, expected_state);
        let requests = qb.received_requests().await.unwrap_or_default();
        let start_calls = requests
            .iter()
            .filter(|request| request.url.path() == "/api/v2/torrents/start")
            .count();
        assert_eq!(start_calls, starts as usize, "{progress}");
        qb.verify().await;
    }
}

#[tokio::test]
async fn a_definition_indexer_that_serves_torrents_is_a_cross_seed_target() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    crate::definition_support::store_definition(
        &fixture.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    let indexer_id = fixture
        .add_definition_indexer(&tracker, "Definition Target", "tracker")
        .await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(title, "1", "12.3 KB", "5", "2026-11-22T18:30:00Z"),
    )
    .await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::run(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    assert_eq!(rows[0].target_indexer_id, Some(indexer_id));
    assert_eq!(rows[0].target_info_hash.as_deref(), Some(TARGET_HASH));
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn removing_a_completed_torrent_keeps_files_another_torrent_uses() {
    let fixture = Fixture::new().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), true).await;
    fixture
        .add_source_download(client_id, None, "imported")
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(SOURCE_HASH))
        .and(body_string_contains("deleteFiles=false"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qb)
        .await;
    let mut list = source_and_target("uploading", 1.0);
    let mut source = list.as_array_mut().unwrap().remove(0);
    source["state"] = json!("stoppedUP");
    source["ratio"] = json!(1.5);
    source["ratio_limit"] = json!(1.0);
    list.as_array_mut().unwrap().push(source);
    qb_info_responses(&qb, &[list]).await;

    let mut poller = Poller::new();
    poller.poll(&fixture.state, 1000, 2).await.unwrap();

    qb.verify().await;
}

#[tokio::test]
async fn the_scan_stays_inside_the_query_limit() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let indexer_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let model = db::indexers::find(&fixture.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    let values = db::indexers::Values {
        name: model.model.name,
        kind: model.model.kind,
        url: model.model.url,
        api_key: model.model.api_key,
        categories: model.model.categories,
        tv_categories: model.model.tv_categories,
        priority: model.model.priority,
        proxy_id: model.model.proxy_id,
        enabled: model.model.enabled,
        enable_rss: model.model.enable_rss,
        enable_automatic_search: model.model.enable_automatic_search,
        enable_interactive_search: model.model.enable_interactive_search,
        enable_cross_seed: true,
        minimum_delay_seconds: 0,
        query_limit: 1,
        query_limit_period: "day".into(),
        grab_limit: 0,
        grab_limit_period: "day".into(),
        request_timeout_seconds: model.model.request_timeout_seconds,
        minimum_seeders: None,
        seed_ratio: None,
        seed_time_minutes: None,
        season_pack_seed_time_minutes: None,
        seed_rule: "both".into(),
        prefer_magnet: true,
        definition_id: None,
        settings: serde_json::json!({}),
        tags: Vec::new(),
    };
    db::indexers::update(&fixture.state.db, indexer_id, values)
        .await
        .unwrap();
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(xml(CAPS))
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&feed(&[(
            title,
            "target-guid",
            12_345,
            Some(&url),
            None,
        )])))
        .expect(1)
        .mount(&tracker)
        .await;
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;

    api::cross_seed::run(&fixture.state).await.unwrap();
    api::cross_seed::run(&fixture.state).await.unwrap();

    let requests = tracker.received_requests().await.unwrap_or_default();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "movie"))
            .count(),
        1,
        "a reached query limit sends no request"
    );
    let model = db::indexers::find(&fixture.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(model.consecutive_failures, 0);
    assert!(model.backoff_until.is_none());
}

#[tokio::test]
async fn the_scan_stays_inside_the_grab_limit() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let model = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let stored = db::indexers::find(&fixture.state.db, model)
        .await
        .unwrap()
        .unwrap();
    let values = db::indexers::Values {
        name: stored.model.name,
        kind: stored.model.kind,
        url: stored.model.url,
        api_key: stored.model.api_key,
        categories: stored.model.categories,
        tv_categories: stored.model.tv_categories,
        priority: stored.model.priority,
        proxy_id: stored.model.proxy_id,
        enabled: stored.model.enabled,
        enable_rss: stored.model.enable_rss,
        enable_automatic_search: stored.model.enable_automatic_search,
        enable_interactive_search: stored.model.enable_interactive_search,
        enable_cross_seed: true,
        minimum_delay_seconds: 0,
        query_limit: 0,
        query_limit_period: "day".into(),
        grab_limit: 1,
        grab_limit_period: "day".into(),
        request_timeout_seconds: stored.model.request_timeout_seconds,
        minimum_seeders: None,
        seed_ratio: None,
        seed_time_minutes: None,
        season_pack_seed_time_minutes: None,
        seed_rule: "both".into(),
        prefer_magnet: true,
        definition_id: None,
        settings: serde_json::json!({}),
        tags: Vec::new(),
    };
    db::indexers::update(&fixture.state.db, model, values)
        .await
        .unwrap();
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    // Make the source file a different size so the first release is rejected
    // after its file was fetched, and the second needs another grab slot.
    std::fs::write(&fixture.source_content, vec![0u8; 999]).unwrap();
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    let url = format!("{}/dl/1.torrent", tracker.uri());
    // Both candidates have the source size so both are fetched if allowed.
    let feed_body = feed(&[
        (title, "guid-one", 12_345, Some(&url), None),
        (title, "guid-two", 12_345, Some(&url), None),
    ]);
    mount_search(&tracker, &feed_body).await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "rejected");
    assert_eq!(rows[0].match_kind.as_deref(), Some("no match"));
    assert_eq!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|request| request.url.path() == "/dl/1.torrent")
            .count(),
        1,
        "the second release is not fetched past the grab limit"
    );
}

#[tokio::test]
async fn seeding_obligations_and_share_limits_apply_to_the_cross_seed() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let share = Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .and(body_string_contains(format!("hashes={TARGET_HASH}")))
        .and(body_string_contains("ratioLimit=1.5"))
        .and(body_string_contains("seedingTimeLimit=120"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount_as_scoped(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let indexer_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let stored = db::indexers::find(&fixture.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    let values = db::indexers::Values {
        name: stored.model.name,
        kind: stored.model.kind,
        url: stored.model.url,
        api_key: stored.model.api_key,
        categories: stored.model.categories,
        tv_categories: stored.model.tv_categories,
        priority: stored.model.priority,
        proxy_id: stored.model.proxy_id,
        enabled: stored.model.enabled,
        enable_rss: stored.model.enable_rss,
        enable_automatic_search: stored.model.enable_automatic_search,
        enable_interactive_search: stored.model.enable_interactive_search,
        enable_cross_seed: true,
        minimum_delay_seconds: 0,
        query_limit: 0,
        query_limit_period: "day".into(),
        grab_limit: 0,
        grab_limit_period: "day".into(),
        request_timeout_seconds: stored.model.request_timeout_seconds,
        minimum_seeders: None,
        seed_ratio: Some(1.5),
        seed_time_minutes: Some(120),
        season_pack_seed_time_minutes: None,
        seed_rule: "either".into(),
        prefer_magnet: true,
        definition_id: None,
        settings: serde_json::json!({}),
        tags: Vec::new(),
    };
    db::indexers::update(&fixture.state.db, indexer_id, values)
        .await
        .unwrap();
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let obligation: SeedObligation = serde_json::from_value(
        rows[0]
            .seed_obligation
            .clone()
            .expect("the obligation is stored"),
    )
    .expect("the obligation decodes");
    assert_eq!(
        obligation,
        SeedObligation::new(Some(1.5), Some(120 * 60), SeedRule::Either).unwrap()
    );
    drop(share);
    qb.verify().await;
}

#[tokio::test]
async fn rss_results_find_matches_for_older_downloads() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture
        .add_source_download(client_id, None, "imported")
        .await;
    let indexer_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    // RSS sync fetches the feed of the target indexer; its new item matches
    // the older completed download.
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(xml(CAPS))
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&feed(&[(title, "rss-guid", 12_345, Some(&url), None)])))
        .mount(&tracker)
        .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::on_rss(
        &fixture.state,
        &[(
            indexer_id,
            "Target".into(),
            vec![unseenarr_core::indexer::IndexerRelease {
                protocol: unseenarr_core::scoring::Protocol::Torrent,
                title: title.into(),
                guid: "rss-guid".into(),
                size: Some(12_345),
                download_url: Some(url),
                magnet_url: None,
                info_hash: None,
                seeders: Some(10),
                peers: Some(12),
                published: None,
                usenet_date: None,
                categories: vec![2000],
                grabs: None,
                imdb_id: None,
                tmdb_id: None,
                files: None,
                poster: None,
                group: None,
                password_protected: None,
                indexer_flags: Vec::new(),
                minimum_ratio: None,
                minimum_seed_time_seconds: None,
            }],
        )],
    )
    .await
    .unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn the_poll_and_rss_return_while_a_recheck_waits() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 0).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("apikey", "key"))
        .and(query_param_is_missing("imdbid"))
        .respond_with(xml(&empty_rss_feed()))
        .mount(&tracker)
        .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
        ],
    )
    .await;
    let shutdown = fixture.state.shutdown.clone();
    let handle = tokio::spawn(api::cross_seed::worker(fixture.state.clone()));
    api::cross_seed::trigger_poll(&fixture.state);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let received = qb.received_requests().await.unwrap_or_default();
        if received
            .iter()
            .any(|request| request.url.path() == "/api/v2/torrents/recheck")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the worker never reached the recheck"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut poller = Poller::new();
    tokio::time::timeout(Duration::from_secs(2), poller.poll(&fixture.state, 1000, 2))
        .await
        .expect("the download poll waited for the recheck")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), api::rss::run(&fixture.state))
        .await
        .expect("the RSS run waited for the recheck")
        .unwrap();

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the worker did not stop with shutdown")
        .unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "adding");
    assert!(
        qb.received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.url.path() != "/api/v2/torrents/start"),
        "an interrupted recheck must not start the torrent"
    );
}

#[tokio::test]
async fn completion_search_covers_only_downloads_completed_after_the_switch_turned_on() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let old_one = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let old_two = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let old_three = "cccccccccccccccccccccccccccccccccccccccc";
    let old_one_id = fixture
        .add_source_with(
            client_id,
            None,
            old_one,
            "imported",
            Some("2020-01-01T00:00:00.000Z"),
            12_345,
        )
        .await;
    let old_two_id = fixture
        .add_source_with(
            client_id,
            None,
            old_two,
            "imported",
            Some("2021-01-01T00:00:00.000Z"),
            12_345,
        )
        .await;
    let old_three_id = fixture
        .add_source_with(client_id, None, old_three, "imported", None, 12_345)
        .await;
    let new_id = fixture
        .add_source_with(
            client_id,
            None,
            SOURCE_HASH,
            "completed",
            Some(&db::now()),
            12_345,
        )
        .await;
    let mut torrents = Vec::new();
    for hash in [old_one, old_two, old_three, SOURCE_HASH] {
        let mut list = fixture.source_torrent_for(hash, 12_345, 1.0);
        torrents.push(list.as_array_mut().unwrap().remove(0));
    }
    let all_sources = json!(torrents);
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(CAPS))
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(&feed(&[])))
        .expect(1)
        .mount(&tracker)
        .await;
    qb_info_responses(&qb, &[all_sources]).await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&old_one_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_none()
    );
    assert!(
        tracking
            .get(&old_two_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_none()
    );
    assert!(
        tracking
            .get(&old_three_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_none()
    );
    assert!(
        tracking
            .get(&new_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_some()
    );
    let requests = tracker.received_requests().await.unwrap_or_default();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "movie"))
            .count(),
        1,
        "only the newly completed source was searched"
    );
}

#[tokio::test]
async fn renamed_single_file_cross_seed_links_inside_the_holder_with_remote_separators() {
    let fixture = Fixture::new_with_source("Old.Movie.mkv").await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let local_downloads = fixture.dir.path().join("downloads");
    let client_id = fixture
        .add_client_mapped(
            &qb.uri(),
            false,
            Some(r"D:\downloads"),
            Some(&local_downloads.to_string_lossy()),
        )
        .await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    let remote_content = r"D:\downloads\The.Matrix.1999.1080p.BluRay.x264-GRP\Old.Movie.mkv";
    let remote_save = r"D:\downloads\The.Matrix.1999.1080p.BluRay.x264-GRP";
    let source = source_torrent_raw(SOURCE_HASH, 12_345, remote_content, remote_save, 1.0);
    let mut listed = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    listed
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut checking = source.clone();
    let mut target = target_torrent("checkingUP", 0.0);
    checking
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut complete = source.clone();
    let mut complete_target = target_torrent("pausedUP", 1.0);
    complete
        .as_array_mut()
        .unwrap()
        .push(complete_target.as_array_mut().unwrap().remove(0));
    qb_info_responses(
        &qb,
        &[
            source.clone(),
            source,
            listed.clone(),
            listed,
            checking,
            complete,
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    assert_eq!(rows[0].match_kind.as_deref(), Some("renamed"));
    let expected_remote =
        format!(r"D:\downloads\The.Matrix.1999.1080p.BluRay.x264-GRP\.cross-seed\{TARGET_HASH}");
    assert_eq!(
        rows[0].target_save_path.as_deref(),
        Some(expected_remote.as_str())
    );
    let expected_local = local_downloads
        .join("The.Matrix.1999.1080p.BluRay.x264-GRP")
        .join(".cross-seed")
        .join(TARGET_HASH)
        .join("Matrixtest");
    assert!(expected_local.is_file(), "{}", expected_local.display());
    qb.verify().await;
}

#[tokio::test]
async fn renamed_folder_cross_seed_links_beside_the_source_folder() {
    let mut fixture = Fixture::new().await;
    fixture.source_content = fixture.dir.path().join("downloads").join("MultiRelease");
    std::fs::create_dir_all(&fixture.source_content).unwrap();
    std::fs::write(fixture.source_content.join("old-movie.mkv"), vec![1u8; 100]).unwrap();
    std::fs::write(fixture.source_content.join("old-extra.srt"), vec![2u8; 200]).unwrap();
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_with(
            client_id,
            None,
            SOURCE_HASH,
            "completed",
            Some(&db::now()),
            300,
        )
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 300, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, MULTI_TORRENT.to_vec(), 1).await;
    let source = fixture.source_torrent_for(SOURCE_HASH, 300, 1.0);
    let mut listed = source.clone();
    let mut target = target_torrent_with(MULTI_HASH, 300, "pausedUP", 1.0);
    listed
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut checking = source.clone();
    let mut target = target_torrent_with(MULTI_HASH, 300, "checkingUP", 0.0);
    checking
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut complete = source.clone();
    let mut target = target_torrent_with(MULTI_HASH, 300, "pausedUP", 1.0);
    complete
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    qb_info_responses(
        &qb,
        &[
            source.clone(),
            source,
            listed.clone(),
            listed,
            checking,
            complete,
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    assert_eq!(rows[0].match_kind.as_deref(), Some("renamed"));
    let expected_local = fixture
        .source_content
        .parent()
        .unwrap()
        .join(".cross-seed")
        .join(MULTI_HASH);
    assert_eq!(
        rows[0].target_save_path.as_deref(),
        Some(expected_local.to_string_lossy().as_ref())
    );
    assert!(expected_local.join("movie.mkv").is_file());
    assert!(expected_local.join("extra.srt").is_file());
    qb.verify().await;
}

#[tokio::test]
async fn a_temporary_client_error_keeps_adding_then_a_later_resume_settles() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_start(&qb, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/recheck"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    db::cross_seeds::insert_checked(
        &fixture.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: None,
            target_indexer_id: Some(target_id),
            source_hash: SOURCE_HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_indexer_name: "Target".into(),
            target_guid: "target-guid".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: Some("/downloads".into()),
            match_kind: Some("exact".into()),
            state: "adding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&qb)
        .await;
    qb_info_responses(
        &qb,
        &[
            target_torrent("pausedUP", 1.0),
            target_torrent("checkingUP", 1.0),
            target_torrent("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows[0].state, "adding", "{rows:?}");
    assert!(
        qb.received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.url.path() != "/api/v2/torrents/start")
    );

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    qb.verify().await;
}

#[tokio::test]
async fn a_rounded_release_size_within_two_percent_still_matches() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[
            (title, "far-guid", 13_000, Some(&url), None),
            (title, "near-guid", 12_450, Some(&url), None),
        ]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    assert_eq!(rows[0].target_guid, "near-guid");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn a_failed_upload_is_cleared_by_resume_and_retried_by_a_later_scan() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_start(&qb, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .expect(1)
        .mount(&qb)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qb)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/recheck"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 2).await;
    let source = fixture.source_torrent(1.0);
    let mut paused = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    paused
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut checking = source.clone();
    let mut target = target_torrent("checkingUP", 0.0);
    checking
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut complete = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    complete
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    qb_info_responses(
        &qb,
        &[
            source.clone(),
            source.clone(),
            source.clone(),
            source.clone(),
            source,
            paused.clone(),
            paused,
            checking,
            complete,
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "adding", "{rows:?}");

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    assert!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a missing torrent deletes the row so it can be checked again"
    );

    api::cross_seed::run(&fixture.state).await.unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn a_target_torrent_in_another_category_is_rejected_without_uploading() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    let source = fixture.source_torrent(1.0);
    let mut all = source.clone();
    all.as_array_mut().unwrap().push(json!({
        "hash": TARGET_HASH,
        "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
        "category": "manual-cross-seed",
        "state": "uploading",
        "progress": 1.0,
        "size": 12_345_i64,
        "ratio": 0.0,
        "seeding_time": 0,
        "save_path": "/downloads",
        "content_path": "/downloads/Matrixtest",
    }));
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(source))
        .mount(&qb)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param_is_missing("category"))
        .respond_with(ResponseTemplate::new(200).set_body_json(all))
        .mount(&qb)
        .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "rejected", "{rows:?}");
    assert_eq!(rows[0].target_info_hash.as_deref(), Some(TARGET_HASH));
    assert!(
        rows[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("already in the client")),
        "{:?}",
        rows[0].reason
    );
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn a_rejected_upload_is_final_and_removes_the_renamed_links() {
    let fixture = Fixture::new_with_source("Old.Movie.mkv").await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[fixture.source_torrent(1.0), fixture.source_torrent(1.0)],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "rejected", "{rows:?}");
    let link_dir = fixture
        .source_content
        .parent()
        .unwrap()
        .join(".cross-seed")
        .join(TARGET_HASH);
    assert!(!link_dir.exists(), "the rejected upload leaves no links");
    assert!(fixture.source_content.is_file(), "the source file stays");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn a_failed_renamed_upload_is_cleaned_up_and_retried_by_a_later_scan() {
    let fixture = Fixture::new_with_source("Old.Movie.mkv").await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_start(&qb, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .expect(1)
        .mount(&qb)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qb)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/recheck"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 2).await;
    let source = fixture.source_torrent(1.0);
    let mut paused = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    paused
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut checking = source.clone();
    let mut target = target_torrent("checkingUP", 0.0);
    checking
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    let mut complete = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    complete
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    qb_info_responses(
        &qb,
        &[
            source.clone(),
            source.clone(),
            source.clone(),
            source.clone(),
            source,
            paused.clone(),
            paused,
            checking,
            complete,
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    let link_dir = fixture
        .source_content
        .parent()
        .unwrap()
        .join(".cross-seed")
        .join(TARGET_HASH);
    assert!(
        link_dir.exists(),
        "the failed add left the links for the retry"
    );
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "adding", "{rows:?}");

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    assert!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a missing torrent deletes the row so it can be checked again"
    );
    assert!(!link_dir.exists(), "the missing torrent removes the links");

    api::cross_seed::run(&fixture.state).await.unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    assert!(link_dir.exists(), "the retry links the renamed files again");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn a_missing_torrent_after_the_recheck_deletes_the_row_and_removes_links() {
    let fixture = Fixture::new_with_source("Old.Movie.mkv").await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 12_345, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    let source = fixture.source_torrent(1.0);
    let mut listed = source.clone();
    let mut target = target_torrent("pausedUP", 1.0);
    listed
        .as_array_mut()
        .unwrap()
        .push(target.as_array_mut().unwrap().remove(0));
    qb_info_responses(&qb, &[source.clone(), source.clone(), listed, source]).await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    assert!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a torrent missing after the add deletes the row"
    );
    let link_dir = fixture
        .source_content
        .parent()
        .unwrap()
        .join(".cross-seed")
        .join(TARGET_HASH);
    assert!(!link_dir.exists(), "the deleted row removes the links");
    tracker.verify().await;
    qb.verify().await;
}

#[tokio::test]
async fn on_rss_skips_a_backed_off_indexer() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture
        .add_source_download(client_id, None, "imported")
        .await;
    let indexer_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    db::indexers::record_failure(
        &fixture.state.db,
        indexer_id,
        Some(Duration::from_secs(3_600)),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";

    api::cross_seed::on_rss(
        &fixture.state,
        &[(
            indexer_id,
            "Target".into(),
            vec![rss_release(title, "rss-guid", &url)],
        )],
    )
    .await
    .unwrap();

    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "a backed-off indexer gets no cross-seed request"
    );
    assert!(
        db::cross_seeds::list_all(&fixture.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn process_candidate_records_a_successful_torrent_download() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture
        .add_source_download(client_id, None, "imported")
        .await;
    let indexer_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .state
        .db
        .execute_unprepared(&format!(
            "UPDATE indexers SET consecutive_failures = 1, \
             backoff_until = '2000-01-01T00:00:00.000Z' WHERE id = {indexer_id}"
        ))
        .await
        .unwrap();
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::on_rss(
        &fixture.state,
        &[(
            indexer_id,
            "Target".into(),
            vec![rss_release(title, "rss-guid", &url)],
        )],
    )
    .await
    .unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    let indexer = db::indexers::find(&fixture.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(indexer.consecutive_failures, 0);
    qb.verify().await;
}

#[tokio::test]
async fn after_poll_excludes_the_source_indexer() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let source_id = fixture
        .add_source_with(
            client_id,
            Some(target_id),
            SOURCE_HASH,
            "completed",
            Some(&db::now()),
            12_345,
        )
        .await;
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&source_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_none()
    );
    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the source indexer is never a target"
    );
}

#[tokio::test]
async fn after_poll_does_not_mark_a_search_when_every_indexer_was_skipped() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let source_id = fixture
        .add_source_with(
            client_id,
            None,
            SOURCE_HASH,
            "completed",
            Some(&db::now()),
            12_345,
        )
        .await;
    db::indexers::record_failure(
        &fixture.state.db,
        target_id,
        Some(Duration::from_secs(3_600)),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&source_id)
            .and_then(|row| row.searched_at.as_ref())
            .is_none()
    );
    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

#[tokio::test]
async fn resume_settles_an_adding_row_when_the_target_indexer_is_off() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_start(&qb, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/recheck"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qb)
        .await;
    let share = Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .and(body_string_contains(format!("hashes={TARGET_HASH}")))
        .and(body_string_contains("ratioLimit=1.5"))
        .and(body_string_contains("seedingTimeLimit=120"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount_as_scoped(&qb)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", false).await;
    fixture
        .state
        .db
        .execute_unprepared(&format!(
            "UPDATE indexers SET seed_ratio = 1.5, seed_time_minutes = 120 WHERE id = {target_id}"
        ))
        .await
        .unwrap();
    db::cross_seeds::insert_checked(
        &fixture.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: None,
            target_indexer_id: Some(target_id),
            source_hash: SOURCE_HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_indexer_name: "Target".into(),
            target_guid: "target-guid".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: Some("/downloads".into()),
            match_kind: Some("exact".into()),
            state: "adding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    qb_info_responses(
        &qb,
        &[
            target_torrent("pausedUP", 1.0),
            target_torrent("checkingUP", 1.0),
            target_torrent("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding", "{rows:?}");
    drop(share);
    qb.verify().await;
}

#[tokio::test]
async fn a_renamed_target_outside_the_mapped_root_is_rejected() {
    let mut fixture = Fixture::new().await;
    fixture.source_content = fixture.dir.path().join("downloads");
    std::fs::create_dir_all(&fixture.source_content).unwrap();
    std::fs::write(fixture.source_content.join("old-movie.mkv"), vec![1u8; 100]).unwrap();
    std::fs::write(fixture.source_content.join("old-extra.srt"), vec![2u8; 200]).unwrap();
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&qb)
        .await;
    let local_downloads = fixture.dir.path().join("downloads");
    let client_id = fixture
        .add_client_mapped(
            &qb.uri(),
            false,
            Some(r"D:\downloads"),
            Some(&local_downloads.to_string_lossy()),
        )
        .await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_with(
            client_id,
            None,
            SOURCE_HASH,
            "completed",
            Some(&db::now()),
            300,
        )
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    mount_search(
        &tracker,
        &feed(&[(title, "target-guid", 300, Some(&url), None)]),
    )
    .await;
    mount_tracker_file(&tracker, MULTI_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[source_torrent_raw(
            SOURCE_HASH,
            300,
            r"D:\downloads",
            r"D:\downloads",
            1.0,
        )],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "rejected", "{rows:?}");
    assert!(
        rows[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("mapped path")),
        "{:?}",
        rows[0].reason
    );
    assert!(!local_downloads.join(".cross-seed").exists());
    qb.verify().await;
}

#[tokio::test]
async fn resume_marks_a_moved_category_torrent_failed_and_keeps_its_links() {
    let fixture = Fixture::new_with_source("Old.Movie.mkv").await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let link_dir = fixture
        .source_content
        .parent()
        .unwrap()
        .join(".cross-seed")
        .join(TARGET_HASH);
    std::fs::create_dir_all(&link_dir).unwrap();
    std::fs::hard_link(&fixture.source_content, link_dir.join("Old.Movie.mkv")).unwrap();
    let mut moved = target_torrent("pausedUP", 1.0);
    moved[0]["category"] = json!("manual-category");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qb)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param_is_missing("category"))
        .respond_with(ResponseTemplate::new(200).set_body_json(moved))
        .mount(&qb)
        .await;
    db::cross_seeds::insert_checked(
        &fixture.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: None,
            target_indexer_id: Some(target_id),
            source_hash: SOURCE_HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_indexer_name: "Target".into(),
            target_guid: "target-guid".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: Some(link_dir.to_string_lossy().into_owned()),
            match_kind: Some("renamed".into()),
            state: "adding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .unwrap();

    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "failed", "{rows:?}");
    assert!(
        rows[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("another category")),
        "{:?}",
        rows[0].reason
    );
    assert!(link_dir.join("Old.Movie.mkv").is_file());
    assert!(fixture.source_content.is_file());
}

#[tokio::test]
async fn turning_cross_seeding_off_leaves_existing_torrents_and_rows_alone() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&qb)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(xml(CAPS))
        .expect(0)
        .mount(&tracker)
        .await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    db::settings::set_bool(&fixture.state.db, "cross_seed.enabled", false)
        .await
        .unwrap();
    let adding = db::cross_seeds::insert_checked(
        &fixture.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: None,
            target_indexer_id: Some(target_id),
            source_hash: SOURCE_HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_indexer_name: "Target".into(),
            target_guid: "adding-guid".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: None,
            match_kind: Some("exact".into()),
            state: "adding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let seeding = db::cross_seeds::insert_checked(
        &fixture.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: None,
            target_indexer_id: Some(target_id),
            source_hash: SOURCE_HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_indexer_name: "Target".into(),
            target_guid: "seeding-guid".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            target_info_hash: Some("4444444444444444444444444444444444444444".into()),
            target_save_path: None,
            match_kind: Some("exact".into()),
            state: "seeding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .unwrap();

    api::cross_seed::after_poll(&fixture.state).await.unwrap();
    api::cross_seed::run(&fixture.state).await.unwrap();
    api::cross_seed::resume_pending(&fixture.state)
        .await
        .unwrap();
    assert_eq!(api::cross_seed::scan_all(&fixture.state).await.unwrap(), 0);
    assert!(
        !api::cross_seed::scan_download(&fixture.state, source_id)
            .await
            .unwrap()
    );

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let adding_row = rows.iter().find(|row| row.id == adding.id).unwrap();
    assert_eq!(adding_row.state, "adding");
    let seeding_row = rows.iter().find(|row| row.id == seeding.id).unwrap();
    assert_eq!(seeding_row.state, "seeding");
    qb.verify().await;
    tracker.verify().await;
}

#[tokio::test]
async fn custom_tag_and_categories_apply_to_the_cross_seed() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    mount_qb_add(&qb).await;
    mount_qb_start(&qb, 1).await;
    db::settings::set_string(&fixture.state.db, "cross_seed.tag", "my-tag")
        .await
        .unwrap();
    db::settings::set_string(&fixture.state.db, "cross_seed.categories", "2040,5040")
        .await
        .unwrap();
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let url = format!("{}/dl/1.torrent", tracker.uri());
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    let feed_body = feed(&[(title, "target-guid", 12_345, Some(&url), None)]);
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(xml(CAPS))
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("cat", "2040,5040"))
        .respond_with(xml(&feed_body))
        .expect(1)
        .mount(&tracker)
        .await;
    mount_tracker_file(&tracker, V1_TORRENT.to_vec(), 1).await;
    qb_info_responses(
        &qb,
        &[
            fixture.source_torrent(1.0),
            fixture.source_torrent(1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("pausedUP", 1.0),
            source_and_target("checkingUP", 0.0),
            source_and_target("pausedUP", 1.0),
        ],
    )
    .await;

    api::cross_seed::after_poll(&fixture.state).await.unwrap();

    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "seeding");
    tracker.verify().await;
    qb.verify().await;
    let requests = qb.received_requests().await.unwrap();
    let add = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/torrents/add")
        .expect("add call");
    let body = String::from_utf8_lossy(&add.body);
    assert!(body.contains("my-tag"), "{body}");
    assert!(!body.contains("cross-seed"), "{body}");
}

#[tokio::test]
async fn manual_scan_checks_one_source_or_every_source() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let first = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    let second_hash = "2222222222222222222222222222222222222222";
    let second = fixture
        .add_source_with(
            client_id,
            None,
            second_hash,
            "completed",
            Some(&db::now()),
            12_345,
        )
        .await;
    let mut list = fixture.source_torrent(1.0);
    let mut other = fixture.source_torrent_for(second_hash, 12_345, 1.0);
    list.as_array_mut()
        .unwrap()
        .append(other.as_array_mut().unwrap());
    qb_info_responses(&qb, &[list]).await;
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    let untracked = "http://127.0.0.1:9/dl.torrent";
    mount_search(
        &tracker,
        &feed(&[(
            title,
            "scan-guid",
            12_345,
            Some(untracked),
            Some(SOURCE_HASH),
        )]),
    )
    .await;

    let scanned_one = api::cross_seed::scan_download(&fixture.state, first)
        .await
        .unwrap();
    assert!(scanned_one);
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].source_download_id, Some(first));
    assert_eq!(rows[0].state, "rejected");
    assert_eq!(
        rows[0].reason.as_deref(),
        Some("the release is the same torrent as the source")
    );
    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&first)
            .and_then(|row| row.scanned_at.as_ref())
            .is_some()
    );
    assert!(!tracking.contains_key(&second));

    let scanned_all = api::cross_seed::scan_all(&fixture.state).await.unwrap();
    assert_eq!(scanned_all, 2);
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let second_row = rows
        .iter()
        .find(|row| row.source_download_id == Some(second))
        .expect("the second source row");
    assert_eq!(second_row.state, "rejected");
    assert_eq!(
        second_row.reason.as_deref(),
        Some("the torrent is already in the client")
    );
    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&second)
            .and_then(|row| row.scanned_at.as_ref())
            .is_some()
    );
    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|request| request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "movie"))
            .count()
            >= 3
    );
}

#[tokio::test]
async fn a_scan_counts_and_marks_only_sources_whose_search_ran() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    let target_id = fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    db::indexers::record_failure(
        &fixture.state.db,
        target_id,
        Some(Duration::from_secs(3_600)),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;

    assert!(
        !api::cross_seed::scan_download(&fixture.state, source_id)
            .await
            .unwrap()
    );
    assert_eq!(api::cross_seed::scan_all(&fixture.state).await.unwrap(), 0);
    api::cross_seed::run(&fixture.state).await.unwrap();
    let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
        .await
        .unwrap();
    assert!(
        tracking
            .get(&source_id)
            .and_then(|row| row.scanned_at.as_ref())
            .is_none(),
        "a skipped source must not be marked scanned"
    );
    assert!(
        tracker
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

#[tokio::test]
async fn queued_full_scan_runs_in_the_background_worker() {
    let fixture = Fixture::new().await;
    let tracker = MockServer::start().await;
    let qb = MockServer::start().await;
    mount_qb_base(&qb).await;
    let client_id = fixture.add_client(&qb.uri(), false).await;
    fixture.add_indexer(&tracker.uri(), "Target", true).await;
    let source_id = fixture
        .add_source_download(client_id, None, "completed")
        .await;
    qb_info_responses(&qb, &[fixture.source_torrent(1.0)]).await;
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    let untracked = "http://127.0.0.1:9/dl.torrent";
    mount_search(
        &tracker,
        &feed(&[(
            title,
            "scan-guid",
            12_345,
            Some(untracked),
            Some(SOURCE_HASH),
        )]),
    )
    .await;

    let shutdown = fixture.state.shutdown.clone();
    let handle = tokio::spawn(api::cross_seed::worker(fixture.state.clone()));
    api::cross_seed::trigger_scan_all(&fixture.state);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let tracking = db::cross_seeds::source_tracking(&fixture.state.db)
            .await
            .unwrap();
        if tracking
            .get(&source_id)
            .and_then(|row| row.scanned_at.as_ref())
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the worker never ran the queued scan"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the worker did not stop with shutdown")
        .unwrap();
    let rows = db::cross_seeds::list_all(&fixture.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].source_download_id, Some(source_id));
}
