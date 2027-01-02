//! Sending a searched release to a download client (docs/05-api.md,
//! docs/06-state-machines.md).
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{
    custom_formats, downloads, history, movie_files, movie_profiles, movie_tags,
    quality_profile_custom_formats, quality_profiles, root_folders, tags,
};
use db::indexer_history::Filter;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use unseenarr_core::search::{CachedRelease, CachedTarget, SearchCache};
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const GRAB: &str = "/api/v1/releases/grab";
const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const HASH2: &str = "bbbbccccddddeeeeffff00001111222233334444";
const V1_HASH: &str = "a805d0e7b651acc7a53443c25e96ca80e1c41e30";
const V2_HASH: &str = "253c54923f326448bacb450c7a25186ce9c61053";
const HYBRID_HASH: &str = "0267a6e3f54e7f5b82c9807d772a779fbbfab32a";
const V1_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");
const V2_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v2.torrent");
const HYBRID_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/hybrid.torrent");

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(cache: SearchCache) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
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

    /// A monitored movie with one profile, so a grab has a profile to fill.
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

    async fn add_client(&self, server: &MockServer) -> i64 {
        self.add_named_client(server, "Local", 25, &[]).await
    }

    async fn add_named_client(
        &self,
        server: &MockServer,
        name: &str,
        priority: i32,
        client_tags: &[i32],
    ) -> i64 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/download-clients",
                Some(json!({
                    "name": name,
                    "url": server.uri(),
                    "password": "good",
                    "category": CATEGORY,
                    "priority": priority,
                    "tags": client_tags,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap()
    }

    async fn add_indexer(&self, server: &MockServer, api_key: &str) -> i32 {
        self.add_indexer_kind(server, api_key, "torznab").await
    }

    async fn add_indexer_kind(&self, server: &MockServer, api_key: &str, kind: &str) -> i32 {
        self.add_indexer_values(server, api_key, kind, None).await
    }

    async fn add_named_indexer(&self, server: &MockServer, api_key: &str, name: &str) -> i32 {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: name.into(),
                kind: "torznab".into(),
                url: server.uri(),
                api_key: db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new(api_key),
                ),
                categories: json!([]),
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
                enable_cross_seed: false,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    async fn add_indexer_values(
        &self,
        server: &MockServer,
        api_key: &str,
        kind: &str,
        proxy_id: Option<i32>,
    ) -> i32 {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: "Tracker".into(),
                kind: kind.into(),
                url: server.uri(),
                api_key: db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new(api_key),
                ),
                categories: json!([]),
                tv_categories: json!([]),
                priority: 25,
                proxy_id,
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
                enable_cross_seed: false,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    async fn add_sab_client(&self, server: &MockServer) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "Sab".into(),
                kind: "sabnzbd".into(),
                url: server.uri(),
                username: None,
                password: None,
                api_key: Some(db::secret::encrypt(
                    &self.state.secrets,
                    &db::secret::Secret::new("sabkey"),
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

    /// Gives the movie one tag and returns its id.
    async fn tag_movie(&self, movie_id: i32) -> i32 {
        let tag = tags::ActiveModel {
            label: Set("family".into()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        movie_tags::ActiveModel {
            movie_id: Set(movie_id),
            tag_id: Set(tag.id),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        tag.id
    }
}

/// The calls qBittorrent needs before it accepts a magnet link.
async fn mount_qbittorrent(server: &MockServer, add_status: u16, adds: u64) {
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
        .respond_with(
            ResponseTemplate::new(add_status).set_body_string(if add_status == 200 {
                "Ok."
            } else {
                "Fails."
            }),
        )
        .expect(adds)
        .mount(server)
        .await;
}

/// A release whose torrent file the grab fetches from the tracker.
fn torrent_url_release(
    movie_id: i32,
    movie_profile_id: i32,
    indexer_id: i32,
    url: &str,
) -> CachedRelease {
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    release.magnet_url = None;
    release.download_url = Some(url.to_owned());
    release.info_hash = None;
    release
}

async fn mount_tracker_file(server: &MockServer, route: &str, body: &[u8]) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(server)
        .await;
}

/// An HTTP proxy that records the first request line and answers every GET
/// with `body`.
async fn recording_proxy(body: Vec<u8>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let log = log.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 2048];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                let text = String::from_utf8_lossy(&request);
                if let Some(line) = text.lines().next() {
                    log.lock().unwrap().push(line.to_owned());
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-bittorrent\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    (addr, seen)
}

fn cached_release(movie_id: i32, movie_profile_id: i32, accepted: bool) -> CachedRelease {
    CachedRelease {
        target: CachedTarget::Movie {
            movie_id,
            movie_profile_id,
        },
        indexer_id: 1,
        indexer_name: "Alpha".to_owned(),
        guid: "guid:matrix".to_owned(),
        title: "The.Matrix.1999.1080p.BluRay".to_owned(),
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
        download_url: None,
        magnet_url: Some(format!(
            "magnet:?xt=urn:btih:{HASH}&dn=The.Matrix.1999.1080p.BluRay"
        )),
        info_hash: Some(HASH.to_owned()),
        size: Some(4_000_000_000),
        quality_id: 7,
        custom_format_score: 0,
        protocol: "torrent".to_owned(),
        accepted,
        group: Vec::new(),
    }
}

async fn wait_for_indexer_rows(
    app: &App,
    expected: u64,
) -> Vec<db::entities::indexer_history::Model> {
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

fn tracker_release(
    base: &CachedRelease,
    indexer_id: i32,
    indexer_name: &str,
    route: &str,
    tracker: &MockServer,
) -> CachedRelease {
    let mut release = base.clone();
    release.indexer_id = indexer_id;
    release.indexer_name = indexer_name.to_owned();
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some(format!("{}{route}", tracker.uri()));
    release
}

#[tokio::test]
async fn grab_sends_the_release_with_the_client_category_and_records_it() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let client_id = app.add_client(&server).await;
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_flags = vec![1, 32];
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["downloadClientId"], client_id);
    assert_eq!(reply["clientDownloadId"], HASH);
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(download.state, "queued");
    assert_eq!(download.client_download_id, HASH);
    assert_eq!(download.movie_profile_id, Some(movie_profile_id));
    assert_eq!(download.release_title, "The.Matrix.1999.1080p.BluRay");
    assert_eq!(download.indexer_flags, Some(json!([1, 32])));
    let entries = history::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].event, "grabbed");
    assert_eq!(entries[0].movie_id, Some(movie_id));
    // The id is consumed: a grab is not repeated by accident.
    assert!(app.state.search_cache.get("rel1").is_none());
}

#[tokio::test]
async fn a_grab_limit_refuses_the_next_grab_and_says_when_it_opens_again() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let folder = root_folders::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let second_movie = db::movies::create(
        &app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 604,
                imdb_id: None,
                title: "The Matrix Reloaded".into(),
                original_title: None,
                original_language: None,
                sort_title: "matrix reloaded".into(),
                year: 2003,
                overview: None,
                runtime: Some(138),
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder.id,
            folder_name: "The Matrix Reloaded (2003)".into(),
            monitored: true,
            minimum_availability: "released".into(),
        },
        &[profile.id],
        &[],
    )
    .await
    .unwrap();
    let tracker = MockServer::start().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "grabLimit": 1, "grabLimitPeriod": "day" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let mut first = cached_release(movie_id, movie_profile_id, true);
    first.indexer_id = indexer_id;
    first.indexer_name = "Tracker".into();
    app.state.search_cache.insert("rel1".into(), first);
    let mut second = cached_release(second_movie.model.id, second_movie.profiles[0].id, true);
    second.indexer_id = indexer_id;
    second.indexer_name = "Tracker".into();
    second.guid = "guid:matrix-reloaded".into();
    second.title = "The.Matrix.Reloaded.2003.1080p.BluRay".into();
    second.info_hash = Some(HASH2.to_owned());
    second.magnet_url = Some(format!(
        "magnet:?xt=urn:btih:{HASH2}&dn=The.Matrix.Reloaded.2003.1080p.BluRay"
    ));
    app.state.search_cache.insert("rel2".into(), second);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{reply}");
    assert_eq!(reply["code"], "indexer_grab_limit");
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.contains("Grab limit reached (1 per day)"),
        "{detail}"
    );
    assert!(detail.contains("available again at"), "{detail}");
    assert!(
        app.state.search_cache.get("rel2").is_some(),
        "a refused grab leaves the cached release"
    );
    let (_, indexer) = app
        .owner(Method::GET, &format!("/api/v1/indexers/{indexer_id}"), None)
        .await;
    assert_eq!(indexer["consecutiveFailures"], 0);
    assert!(indexer["backoffUntil"].is_null(), "{indexer}");
    server.verify().await;
}

#[tokio::test]
async fn grab_uses_the_lowest_priority_client_that_serves_the_movie() {
    let alpha = MockServer::start().await;
    mount_qbittorrent(&alpha, 200, 0).await;
    let beta = MockServer::start().await;
    mount_qbittorrent(&beta, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    // Alpha sorts first by name, so name order alone would pick it.
    app.add_named_client(&alpha, "Alpha", 40, &[]).await;
    let beta_id = app.add_named_client(&beta, "Beta", 10, &[]).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["downloadClientId"], beta_id);
    alpha.verify().await;
    beta.verify().await;
}

/// Tags filter the candidates, they do not order them: an untagged client
/// with the lower priority number wins over a tagged client that also
/// serves the movie.
#[tokio::test]
async fn a_tagged_client_has_no_precedence_over_priority() {
    let alpha = MockServer::start().await;
    mount_qbittorrent(&alpha, 200, 1).await;
    let beta = MockServer::start().await;
    mount_qbittorrent(&beta, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let tag_id = app.tag_movie(movie_id).await;
    let alpha_id = app.add_named_client(&alpha, "Alpha", 1, &[]).await;
    app.add_named_client(&beta, "Beta", 50, &[tag_id]).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["downloadClientId"], alpha_id);
    alpha.verify().await;
    beta.verify().await;
}

/// No enabled client serves the movie: the grab is refused before any
/// client is asked.
#[tokio::test]
async fn a_grab_with_no_serving_client_is_refused() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let tag_id = app.tag_movie(movie_id).await;
    // The only client carries a different tag, so it does not serve the movie.
    let other = tags::ActiveModel {
        label: Set("other".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    assert_ne!(other.id, tag_id);
    app.add_named_client(&server, "Local", 1, &[other.id]).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "no_download_client");
    assert!(app.state.search_cache.get("rel1").is_some());
    server.verify().await;
}

#[tokio::test]
async fn a_second_grab_of_the_profile_is_refused() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    app.state.search_cache.insert(
        "rel2".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists");
}

#[tokio::test]
async fn a_client_failure_is_a_bad_gateway_and_leaves_no_download() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 500, 2).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    // The id survives the failure, so the user can retry the same release.
    assert!(app.state.search_cache.get("rel1").is_some());
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert!(app.state.search_cache.get("rel1").is_some());
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        history::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_unknown_or_rejected_release_is_refused() {
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "gone" })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, false),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

/// A release that was accepted at search time but blocklisted before the
/// grab is refused: the cached verdict is not trusted.
#[tokio::test]
async fn a_release_blocklisted_after_the_search_is_refused_at_grab() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    // The same release fails and lands on the blocklist after the search.
    let download = db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(movie_profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 4_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::fail_and_blocklist(
        &app.state.db,
        download.id,
        Some("no space".into()),
        "Download failed",
    )
    .await
    .unwrap()
    .expect("the download moves to failed");

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation");
    assert!(
        reply["detail"].as_str().unwrap().contains("blocklist"),
        "{reply}"
    );
    // The refusal does not spend the cached release.
    assert!(app.state.search_cache.get("rel1").is_some());

    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert!(
        db::downloads::delete_blocklist(&app.state.db, blocked[0].id)
            .await
            .unwrap()
    );

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

/// A release searched while the profile was wanted is refused once the
/// profile's file meets the cutoff.
#[tokio::test]
async fn a_grab_once_the_cutoff_is_met_is_refused() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    // Cutoff at Bluray-1080p (quality 7), and a file of that quality.
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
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
    profile.update(&app.state.db).await.unwrap();
    let file_ids = db::movies::adopt_files(
        &app.state.db,
        movie_id,
        &[db::movies::NewFile {
            relative_path: "The.Matrix.1999.1080p.mkv".into(),
            size: 5_000_000_000,
            quality_id: 7,
            scene_name: None,
            release_group: None,
            edition: None,
            languages: Vec::new(),
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, movie_profile_id, Some(file_ids[0]))
        .await
        .unwrap();
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("cutoff"),
        "{reply}"
    );
    server.verify().await;
}

/// A recheck that refuses a grab stops before the download client, so it
/// neither adds a torrent nor deletes one that another download still needs.
#[tokio::test]
async fn a_refused_recheck_leaves_a_shared_client_item_and_sends_nothing() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let client_id = app.add_client(&server).await;
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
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
    profile.update(&app.state.db).await.unwrap();
    let file_ids = db::movies::adopt_files(
        &app.state.db,
        movie_id,
        &[db::movies::NewFile {
            relative_path: "The.Matrix.1999.1080p.BluRay.mkv".into(),
            size: 5_000_000_000,
            quality_id: 7,
            scene_name: None,
            release_group: None,
            edition: None,
            languages: Vec::new(),
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, movie_profile_id, Some(file_ids[0]))
        .await
        .unwrap();
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(movie_profile_id),
            indexer_id: None,
            download_client_id: Some(client_id as i32),
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("cutoff"),
        "{reply}"
    );
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the shared imported row stays");
    assert_eq!(rows[0].state, "imported");
    assert!(app.state.search_cache.get("rel1").is_some());
    server.verify().await;
}

/// A cached movie release whose flags scored it at search time is rechecked
/// with its flags ignored when the existing file's flags are unknown.
#[tokio::test]
async fn a_grab_recheck_ignores_flags_when_the_movie_file_flags_are_unknown() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let format = custom_formats::ActiveModel {
        name: Set("FreeLeech".into()),
        media_kind: Set("movie".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "FreeLeech",
            "implementation": "IndexerFlagSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 1 }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let link = movie_profiles::Entity::find_by_id(movie_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let profile_model = quality_profiles::Entity::find_by_id(link.quality_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel = profile_model.into();
    profile.upgrade_allowed = Set(true);
    profile.cutoff_quality_id = Set(7);
    profile.min_format_score = Set(0);
    profile.cutoff_format_score = Set(200);
    profile.min_upgrade_format_score = Set(1);
    profile.items = Set(json!([
        { "type": "quality", "qualityId": 3, "allowed": true },
        { "type": "quality", "qualityId": 7, "allowed": true }
    ]));
    profile.update(&app.state.db).await.unwrap();
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(link.quality_profile_id),
        custom_format_id: Set(format.id),
        score: Set(100),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let file_ids = db::movies::adopt_files(
        &app.state.db,
        movie_id,
        &[db::movies::NewFile {
            relative_path: "The.Matrix.1999.1080p.BluRay.mkv".into(),
            size: 5_000_000_000,
            quality_id: 7,
            scene_name: Some("The.Matrix.1999.1080p.BluRay".into()),
            release_group: None,
            edition: None,
            languages: Vec::new(),
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, movie_profile_id, Some(file_ids[0]))
        .await
        .unwrap();
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_flags = vec![1];
    release.custom_format_score = 100;
    app.state.search_cache.insert("rel1".into(), release);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("does not upgrade"),
        "{reply}"
    );
    assert!(
        movie_files::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .len()
            == 1
    );
    server.verify().await;
}

/// A PROPER of the same quality and format score replaces a file at the
/// cutoff, so its grab passes the recheck.
#[tokio::test]
async fn a_proper_grab_upgrades_a_movie_file_at_cutoff() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let file_ids = db::movies::adopt_files(
        &app.state.db,
        movie_id,
        &[db::movies::NewFile {
            relative_path: "The.Matrix.1999.1080p.BluRay.mkv".into(),
            size: 5_000_000_000,
            quality_id: 7,
            scene_name: None,
            release_group: None,
            edition: None,
            languages: Vec::new(),
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, movie_profile_id, Some(file_ids[0]))
        .await
        .unwrap();
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.title = "The.Matrix.1999.PROPER.1080p.BluRay".into();
    release.magnet_url = Some(format!(
        "magnet:?xt=urn:btih:{HASH}&dn=The.Matrix.1999.PROPER.1080p.BluRay"
    ));
    app.state.search_cache.insert("rel1".into(), release);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

/// Two grabs of one movie profile run at the same time: the second waits for
/// the first, sees its download, and is refused, so the client is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_grabs_of_one_profile_add_once() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    app.state.search_cache.insert(
        "rel2".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (first, second) = tokio::join!(
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel1" }))),
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel2" }))),
    );
    let statuses = [first.0, second.0];
    let ok = statuses
        .iter()
        .filter(|status| **status == StatusCode::OK)
        .count();
    let conflict = statuses
        .iter()
        .filter(|status| **status == StatusCode::CONFLICT)
        .count();
    assert_eq!((ok, conflict), (1, 1), "{first:?} {second:?}");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// The client takes the release, then the download row cannot be stored: the
/// release is taken back from the client instead of piling up there.
#[tokio::test]
async fn a_failed_download_insert_takes_the_release_back() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    // The listing before the add is empty; the delete listing sees the
    // torrent this grab added.
    info_sequence(
        &server,
        json!([]),
        1,
        json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
        }]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(HASH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_client(&server).await;
    // A movie profile id that does not exist makes the insert fail after the
    // client accepted the release.
    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, 9999, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The same release grabbed for a second profile of the movie: the active
/// download still owns the client item, so the second grab is refused as a
/// conflict and the item is not taken back.
#[tokio::test]
async fn a_second_profile_grab_of_the_same_release_leaves_the_client_item() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, first_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut second: quality_profiles::ActiveModel = profile.into();
    second.id = Default::default();
    second.name = Set("Second profile".into());
    let second = second.insert(&app.state.db).await.unwrap();
    let movie = db::movies::add_profile(&app.state.db, movie_id, second.id)
        .await
        .unwrap();
    let second_profile_id = movie
        .profiles
        .iter()
        .find(|profile| profile.id != first_profile_id)
        .unwrap()
        .id;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, first_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    app.state.search_cache.insert(
        "rel2".into(),
        cached_release(movie_id, second_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1,
        "only the first profile's download is recorded"
    );
    assert!(
        app.state.search_cache.get("rel2").is_some(),
        "the refused grab keeps the cached release"
    );
    server.verify().await;
}

/// `torrents/info` answers `first` for the first `count` listings, then
/// `second` for every listing after that.
async fn info_sequence(server: &MockServer, first: Value, count: u64, second: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .up_to_n_times(count)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(second))
        .mount(server)
        .await;
}

/// A grab with a session-only download URL fetches the file through the
/// indexer's client and never hands the tracker address or a key to the
/// download client.
#[tokio::test]
async fn a_torrent_file_grab_fetches_through_the_indexer_and_uploads_the_file() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .and(query_param("session", "tracker-session"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        torrent_url_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent?session=tracker-session", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(download.state, "queued");
    assert_eq!(download.client_download_id, V1_HASH);
    let requests = server.received_requests().await.unwrap();
    let add = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/torrents/add")
        .expect("the upload call");
    let body = String::from_utf8_lossy(&add.body);
    assert!(body.contains("name=\"torrents\""), "{body}");
    assert!(body.contains("Matrixtest"), "{body}");
    for request in &requests {
        let text = format!("{} {}", request.url, String::from_utf8_lossy(&request.body));
        assert!(!text.contains("tracker-session"), "{text}");
        assert!(!text.contains("tracker-key"), "{text}");
        assert!(!text.contains(&tracker.uri()), "{text}");
    }
    tracker.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn v1_v2_and_hybrid_torrents_give_the_hash_qbittorrent_reports() {
    for (name, body, expected) in [
        ("v1", V1_TORRENT, V1_HASH),
        ("v2", V2_TORRENT, V2_HASH),
        ("hybrid", HYBRID_TORRENT, HYBRID_HASH),
    ] {
        let tracker = MockServer::start().await;
        mount_tracker_file(&tracker, "/dl/1.torrent", body).await;
        let server = MockServer::start().await;
        mount_qbittorrent(&server, 200, 1).await;
        let app = App::new(SearchCache::new()).await;
        let (movie_id, movie_profile_id) = app.seed_movie().await;
        let indexer_id = app.add_indexer(&tracker, "key").await;
        app.add_client(&server).await;
        app.state.search_cache.insert(
            "rel1".into(),
            torrent_url_release(
                movie_id,
                movie_profile_id,
                indexer_id,
                &format!("{}/dl/1.torrent", tracker.uri()),
            ),
        );
        let (status, reply) = app
            .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {reply}");
        assert_eq!(reply["clientDownloadId"], expected, "{name}");
        tracker.verify().await;
        server.verify().await;
    }
}

/// An HTML login page is not a torrent: the grab fails with a clear error,
/// nothing is added to the client and the cached release stays usable.
#[tokio::test]
async fn an_html_answer_fails_the_grab_and_adds_nothing_to_the_client() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<!DOCTYPE html><html><body><form>Sign in</form></body></html>"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        torrent_url_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_file_invalid", "{reply}");
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.contains("HTML") && detail.contains("torrent"),
        "{detail}"
    );
    assert!(app.state.search_cache.get("rel1").is_some());
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        history::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    tracker.verify().await;
    server.verify().await;
}

/// The outbound URL check applies to the download address and to redirects,
/// and a refused fetch adds nothing to the client.
#[tokio::test]
async fn a_blocked_download_address_or_redirect_fails_before_the_client() {
    for blocked in [
        "http://169.254.169.254/1.torrent",
        "http://[fe80::1]/1.torrent",
    ] {
        let app = App::new(SearchCache::new()).await;
        let (movie_id, movie_profile_id) = app.seed_movie().await;
        let tracker = MockServer::start().await;
        let indexer_id = app.add_indexer(&tracker, "key").await;
        let client = MockServer::start().await;
        mount_qbittorrent(&client, 200, 0).await;
        app.add_client(&client).await;
        app.state.search_cache.insert(
            "rel1".into(),
            torrent_url_release(movie_id, movie_profile_id, indexer_id, blocked),
        );
        let (status, reply) = app
            .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{blocked}: {reply}");
        assert_eq!(reply["code"], "release_download_failed", "{blocked}");
        assert!(client.received_requests().await.unwrap().is_empty());
        assert!(tracker.received_requests().await.unwrap().is_empty());
    }

    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/1.torrent"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 200, 0).await;
    app.add_client(&client).await;
    app.state.search_cache.insert(
        "rel1".into(),
        torrent_url_release(
            movie_id,
            movie_profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    assert!(client.received_requests().await.unwrap().is_empty());
    tracker.verify().await;
}

#[tokio::test]
async fn a_usenet_grab_uploads_the_nzb_and_never_sends_the_indexer_url_or_key() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.nzb"))
        .and(query_param("session", "tracker-session"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<?xml version=\"1.0\"?><nzb><file/></nzb>".to_vec(),
            "application/x-nzb",
        ))
        .expect(1)
        .mount(&tracker)
        .await;
    let sab = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("apikey", "sabkey"))
        .and(query_param("cat", CATEGORY))
        .and(query_param("nzbname", "The.Matrix.1999.1080p.BluRay"))
        .and(body_string_contains("<nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_1"],
        })))
        .expect(1)
        .mount(&sab)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app
        .add_indexer_kind(&tracker, "tracker-key", "newznab")
        .await;
    app.add_sab_client(&sab).await;
    let mut release = cached_release(movie_id, profile_id, true);
    release.indexer_id = indexer_id;
    release.protocol = "usenet".into();
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some(format!(
        "{}/dl/1.nzb?session=tracker-session",
        tracker.uri()
    ));
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], "SABnzbd_nzo_1");
    let requests = sab.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let text = format!(
        "{} {}",
        requests[0].url,
        String::from_utf8_lossy(&requests[0].body)
    );
    assert!(!text.contains(&tracker.uri()), "{text}");
    assert!(!text.contains("tracker-session"), "{text}");
    assert!(!text.contains("tracker-key"), "{text}");
    tracker.verify().await;
    sab.verify().await;
}

#[tokio::test]
async fn an_html_answer_for_an_nzb_fails_the_grab_and_adds_nothing_to_sab() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.nzb"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<!DOCTYPE html><html><body><form>Sign in</form></body></html>"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let sab = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_1"],
        })))
        .expect(0)
        .mount(&sab)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app
        .add_indexer_kind(&tracker, "tracker-key", "newznab")
        .await;
    app.add_sab_client(&sab).await;
    let mut release = cached_release(movie_id, profile_id, true);
    release.indexer_id = indexer_id;
    release.protocol = "usenet".into();
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some(format!("{}/dl/1.nzb", tracker.uri()));
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_file_invalid", "{reply}");
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.contains("HTML") && detail.contains("NZB"),
        "{detail}"
    );
    assert!(sab.received_requests().await.unwrap().is_empty());
    tracker.verify().await;
    sab.verify().await;
}

#[tokio::test]
async fn a_torrent_file_grab_downloads_through_the_configured_proxy() {
    let tracker = MockServer::start().await;
    let (proxy_addr, seen) = recording_proxy(V1_TORRENT.to_vec()).await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/proxies",
            Some(json!({
                "name": "Tracker proxy",
                "url": format!("http://{proxy_addr}"),
                "bypassLocal": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let proxy_id = i32::try_from(reply["id"].as_i64().unwrap()).unwrap();
    let indexer_id = app
        .add_indexer_values(&tracker, "tracker-key", "torznab", Some(proxy_id))
        .await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent?session=tracker-session", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].starts_with("GET http://")
            && seen[0].contains(&format!(
                "{}/dl/1.torrent?session=tracker-session",
                tracker.uri()
            )),
        "{}",
        seen[0]
    );
    assert!(
        tracker.received_requests().await.unwrap().is_empty(),
        "the tracker was called directly"
    );
    server.verify().await;
}

#[tokio::test]
async fn a_grab_follows_a_benign_cross_host_redirect() {
    let cdn = MockServer::start().await;
    mount_tracker_file(&cdn, "/files/1.torrent", V1_TORRENT).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/files/1.torrent", cdn.uri())),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent?session=tracker-session", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    let requests = cdn.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/files/1.torrent");
    assert_eq!(requests[0].url.query(), None);
    assert!(requests[0].headers.get("referer").is_none());
    assert!(requests[0].headers.get("cookie").is_none());
    tracker.verify().await;
    cdn.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn a_usenet_redirect_to_a_magnet_fails_the_grab() {
    let tracker = MockServer::start().await;
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    Mock::given(method("GET"))
        .and(path("/dl/1.nzb"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", magnet.as_str()))
        .expect(1)
        .mount(&tracker)
        .await;
    let sab = MockServer::start().await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app
        .add_indexer_kind(&tracker, "tracker-key", "newznab")
        .await;
    app.add_sab_client(&sab).await;
    let mut release = cached_release(movie_id, profile_id, true);
    release.indexer_id = indexer_id;
    release.protocol = "usenet".into();
    release.magnet_url = None;
    release.info_hash = None;
    release.download_url = Some(format!("{}/dl/1.nzb", tracker.uri()));
    app.state.search_cache.insert("rel".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_file_invalid", "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("redirected the NZB download to a magnet link"),
        "{reply}"
    );
    assert!(sab.received_requests().await.unwrap().is_empty());
    assert!(app.state.search_cache.get("rel").is_some());
    tracker.verify().await;
}

#[tokio::test]
async fn a_redirect_to_an_invalid_magnet_fails_the_grab() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "magnet:?xt=urn:btih:not-a-hash"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_file_invalid", "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("invalid magnet link"),
        "{reply}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(app.state.search_cache.get("rel").is_some());
    tracker.verify().await;
}

#[tokio::test]
async fn a_redirected_magnet_uses_its_own_hash_for_duplicate_detection() {
    let tracker = MockServer::start().await;
    let magnet = format!("magnet:?xt=urn:btih:{HASH2}");
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", magnet.as_str()))
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let client_id = app.add_client(&server).await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id as i32),
            client_download_id: HASH2.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    let mut release = torrent_url_release(
        movie_id,
        profile_id,
        indexer_id,
        &format!("{}/dl/1.torrent", tracker.uri()),
    );
    release.info_hash = Some(HASH.to_owned());
    app.state.search_cache.insert("rel".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists", "{reply}");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "the redirected magnet hash was not checked before the add"
    );
    assert!(app.state.search_cache.get("rel").is_some());
    tracker.verify().await;
}

#[tokio::test]
async fn a_download_error_scrubs_the_passkey_and_api_key_from_the_detail() {
    let tracker = MockServer::start().await;
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("k", "tracker-key")
        .finish();
    let encoded = encoded.strip_prefix("k=").unwrap();
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!(
            "passkey tracker-passkey api tracker-key encoded {encoded}"
        )))
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "tracker-key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent?passkey=tracker-passkey", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    let detail = reply["detail"].as_str().unwrap();
    assert!(detail.contains("[redacted]"), "{detail}");
    for secret in ["tracker-passkey", "tracker-key", encoded] {
        assert!(!detail.contains(secret), "{detail}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    tracker.verify().await;
}

#[tokio::test]
async fn regrab_of_a_failed_download_with_the_same_hash() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 2).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let row = db::entities::downloads::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut row: db::entities::downloads::ActiveModel = row.into();
    row.state = Set("failed".into());
    row.update(&app.state.db).await.unwrap();
    app.state
        .search_cache
        .insert("rel2".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "re-grab of the same hash after a failure: {reply}"
    );
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "the failed row is kept as history: {rows:?}");
    assert_eq!(rows.iter().filter(|row| row.state == "failed").count(), 1);
    assert_eq!(rows.iter().filter(|row| row.state == "queued").count(), 1);
    server.verify().await;
}

#[tokio::test]
async fn regrab_by_torrent_url_does_not_delete_the_seeding_torrent() {
    let tracker = MockServer::start().await;
    mount_tracker_file(&tracker, "/dl/1.torrent", V1_TORRENT).await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": V1_HASH, "name": "The.Matrix.1999.1080p.BluRay", "category": CATEGORY,
            "state": "uploading", "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    let client_id = app.add_client(&server).await;
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id as i32),
            client_download_id: V1_HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let deletes: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path().ends_with("/torrents/delete"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert!(
        deletes.is_empty(),
        "status {status} {reply}, delete calls: {deletes:?}"
    );
    tracker.verify().await;
    server.verify().await;
}

/// A removed row is history: grabbing the same hash again records a new
/// active row and leaves the removed row in place.
#[tokio::test]
async fn regrabbing_a_removed_download_records_a_new_active_row() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 2).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let row = db::entities::downloads::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut row: db::entities::downloads::ActiveModel = row.into();
    row.state = Set("removed".into());
    row.update(&app.state.db).await.unwrap();
    app.state
        .search_cache
        .insert("rel2".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = db::entities::downloads::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "the removed row stays as history: {rows:?}");
    assert_eq!(rows.iter().filter(|row| row.state == "removed").count(), 1);
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    server.verify().await;
}

/// A torrent that already exists in the client without a download row is not
/// taken back when this grab's insert fails for another reason.
#[tokio::test]
async fn an_existing_client_torrent_without_a_row_survives_a_failed_insert() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, _) = app.seed_movie().await;
    app.add_client(&server).await;
    // A missing profile makes the insert fail after the existing torrent was
    // found in the client.
    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, 9999, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    server.verify().await;
}

/// The same holds when the indexer's info hash is wrong: the hash read from
/// the uploaded file identifies the existing torrent.
#[tokio::test]
async fn an_existing_torrent_for_the_parsed_hash_survives_a_failed_insert() {
    let tracker = MockServer::start().await;
    mount_tracker_file(&tracker, "/dl/1.torrent", V1_TORRENT).await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": V1_HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, _) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    // A missing profile makes the insert fail after the existing torrent was
    // found in the client.
    let mut release = torrent_url_release(
        movie_id,
        9999,
        indexer_id,
        &format!("{}/dl/1.torrent", tracker.uri()),
    );
    release.info_hash = Some("f".repeat(40));
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    tracker.verify().await;
    server.verify().await;
}

/// qBittorrent refuses a duplicate magnet with `Fails.`; the torrent already
/// listed in the category is reused and nothing is deleted.
#[tokio::test]
async fn a_duplicate_magnet_refused_by_the_client_reuses_the_listed_torrent() {
    let server = MockServer::start().await;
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
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let client_id = app.add_client(&server).await;
    db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id as i32),
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    app.state
        .search_cache
        .insert("rel".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let active = db::downloads::list_active(&app.state.db).await.unwrap();
    assert_eq!(active.len(), 1);
    assert!(
        !active[0].download.client_item_added,
        "the duplicate grab reused a listed torrent"
    );
    server.verify().await;
}

/// Two grabs of the same hash for different profiles of one movie share the
/// client lock, so the second waits, sees the active row before asking the
/// client, and is refused as a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_grabs_of_one_client_item_from_two_profiles_serialize() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("Ok.")
                .set_delay(Duration::from_millis(300)),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, first_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut second: quality_profiles::ActiveModel = profile.into();
    second.id = Default::default();
    second.name = Set("Second profile".into());
    let second = second.insert(&app.state.db).await.unwrap();
    let movie = db::movies::add_profile(&app.state.db, movie_id, second.id)
        .await
        .unwrap();
    let second_profile_id = movie
        .profiles
        .iter()
        .find(|profile| profile.id != first_profile_id)
        .unwrap()
        .id;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, first_profile_id, true),
    );
    app.state.search_cache.insert(
        "rel2".into(),
        cached_release(movie_id, second_profile_id, true),
    );
    let (first, second) = tokio::join!(
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel1" }))),
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel2" }))),
    );
    let statuses = [first.0, second.0];
    let ok = statuses
        .iter()
        .filter(|status| **status == StatusCode::OK)
        .count();
    let conflicts = statuses
        .iter()
        .filter(|status| **status == StatusCode::CONFLICT)
        .count();
    assert_eq!((ok, conflicts), (1, 1), "{first:?} {second:?}");
    let conflict = if first.0 == StatusCode::CONFLICT {
        &first.1
    } else {
        &second.1
    };
    assert_eq!(conflict["code"], "download_exists", "{conflict}");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    server.verify().await;
}

/// Any add error is a failure; only a duplicate refusal with a known hash
/// lets the grab reuse the listed torrent.
#[tokio::test]
async fn a_client_add_error_that_is_not_a_duplicate_refusal_does_not_reuse_a_listed_torrent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state
        .search_cache
        .insert("rel".into(), cached_release(movie_id, profile_id, true));
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    server.verify().await;
}

/// qBittorrent refuses a duplicate uploaded torrent with `Fails.`; the
/// torrent with the parsed hash already in the category is reused.
#[tokio::test]
async fn a_duplicate_torrent_file_refusal_reuses_the_listed_torrent() {
    let tracker = MockServer::start().await;
    mount_tracker_file(&tracker, "/dl/1.torrent", V1_TORRENT).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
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
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": V1_HASH,
            "name": "Different Internal Name",
            "category": CATEGORY,
            "state": "uploading",
            "progress": 1.0,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    let rows = db::downloads::list_active(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].download.client_download_id, V1_HASH);
    assert!(
        !rows[0].download.client_item_added,
        "the duplicate grab reused a listed torrent"
    );
    tracker.verify().await;
    server.verify().await;
}

/// A redirect to a magnet link is followed: the magnet is sent to the client
/// and the tracker address is never sent to the client.
#[tokio::test]
async fn a_torrent_download_redirect_to_a_magnet_link_sends_the_magnet() {
    let tracker = MockServer::start().await;
    let magnet = format!("magnet:?xt=urn:btih:{HASH}&dn=The.Matrix.1999.1080p.BluRay");
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", magnet.as_str()))
        .expect(1)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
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
        .and(body_string_contains("urls=magnet%3A%3Fxt%3Durn%3Abtih%3A"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel".into(),
        torrent_url_release(
            movie_id,
            profile_id,
            indexer_id,
            &format!("{}/dl/1.torrent?session=tracker-session", tracker.uri()),
        ),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    let rows = db::downloads::list_active(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].download.client_download_id, HASH);
    for request in server.received_requests().await.unwrap() {
        let text = format!("{} {}", request.url, String::from_utf8_lossy(&request.body));
        assert!(!text.contains(&tracker.uri()), "{text}");
        assert!(!text.contains("tracker-session"), "{text}");
    }
    tracker.verify().await;
    server.verify().await;
}

/// A grab in the client add holds the title lock: a delete of the same movie
/// waits for it, then answers 409 and leaves the new download row. Once the
/// delete succeeds, a new grab of the movie answers 404 before it touches
/// the client, so nothing is left to take back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_during_a_grab_waits_then_refuses_with_active_downloads() {
    let server = MockServer::start().await;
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
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("Ok.")
                .set_delay(Duration::from_millis(500)),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );

    let grab = app.owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })));
    let delete = async {
        let mut seen = false;
        for _ in 0..200 {
            if server.received_requests().await.is_some_and(|requests| {
                requests
                    .iter()
                    .any(|request| request.url.path() == "/api/v2/torrents/add")
            }) {
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(seen, "the add request never reached the client");
        app.owner(Method::DELETE, &format!("/api/v1/movies/{movie_id}"), None)
            .await
    };
    let ((grab_status, grab_reply), (delete_status, delete_reply)) = tokio::join!(grab, delete);
    assert_eq!(grab_status, StatusCode::OK, "{grab_reply}");
    assert_eq!(delete_status, StatusCode::CONFLICT, "{delete_reply}");
    assert_eq!(delete_reply["code"], "active_downloads");
    let detail = delete_reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("The.Matrix.1999.1080p.BluRay"), "{detail}");
    assert!(detail.contains("queued"), "{detail}");
    assert!(
        db::movies::find(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_some()
    );
    let active = db::downloads::list_active(&app.state.db).await.unwrap();
    assert_eq!(active.len(), 1);
    let download_id = active[0].download.id;

    db::downloads::mark_removed(&app.state.db, download_id, false, "Removed from queue")
        .await
        .unwrap();
    let (status, reply) = app
        .owner(Method::DELETE, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(
        db::movies::find(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_none()
    );

    app.state.search_cache.insert(
        "rel2".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel2" })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    server.verify().await;
}

#[tokio::test]
async fn a_release_outside_the_profiles_sizes_is_refused_at_grab() {
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let link = movie_profiles::Entity::find_by_id(movie_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(link.quality_profile_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    profile.quality_sizes = Set(Some(json!([{
        "qualityId": 7,
        "minSize": 50.0,
        "preferredSize": null,
        "maxSize": null
    }])));
    profile.update(&app.state.db).await.unwrap();

    // 4 GB over 136 minutes is 28.7 MiB/min, below the profile's 50.
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("minimum size"),
        "{reply}"
    );
    assert!(
        app.state.search_cache.get("rel1").is_some(),
        "the refused grab keeps the cached release"
    );
}

#[tokio::test]
async fn a_movie_grab_rejects_a_release_above_the_profiles_max_size() {
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let link = movie_profiles::Entity::find_by_id(movie_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(link.quality_profile_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    profile.quality_sizes = Set(Some(json!([{
        "qualityId": 7,
        "minSize": 0.0,
        "preferredSize": null,
        "maxSize": 20.0
    }])));
    profile.update(&app.state.db).await.unwrap();

    // 4 GB over 136 minutes is 28.7 MiB/min, above the profile's 20.
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("maximum size"),
        "{reply}"
    );
    assert!(
        app.state.search_cache.get("rel1").is_some(),
        "the refused grab keeps the cached release"
    );
}

#[tokio::test]
async fn a_movie_grab_uses_the_profiles_sizes_over_the_shared_ones() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let link = movie_profiles::Entity::find_by_id(movie_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(link.quality_profile_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();

    // 20 GB over 136 minutes is 140.2 MiB/min. The shared WEBDL-1080p
    // definition allows at most 100, so the grab refuses the release.
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.title = "The.Matrix.1999.1080p.WEBDL.x264-GROUP".into();
    release.quality_id = 3;
    release.size = Some(20_000_000_000);
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("maximum size"),
        "{reply}"
    );

    // The profile's own 200 maximum accepts the same cached release.
    profile.quality_sizes = Set(Some(json!([{
        "qualityId": 3,
        "minSize": 0.0,
        "preferredSize": null,
        "maxSize": 200.0
    }])));
    profile.update(&app.state.db).await.unwrap();
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

#[tokio::test]
async fn a_grouped_grab_falls_back_to_the_next_source_after_a_404() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/missing.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/ok.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let alpha_id = app.add_named_indexer(&tracker, "alpha-key", "Alpha").await;
    let beta_id = app.add_named_indexer(&tracker, "beta-key", "Beta").await;
    app.add_client(&client).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let mut first = tracker_release(&base, alpha_id, "Alpha", "/dl/missing.torrent", &tracker);
    first.group = vec!["first".into(), "second".into()];
    let mut second = tracker_release(&base, beta_id, "Beta", "/dl/ok.torrent", &tracker);
    second.guid = "guid:second".into();
    second.group = first.group.clone();
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("second".into(), second);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(download.indexer_id, Some(beta_id));
    assert_eq!(download.client_download_id, V1_HASH);
    assert!(app.state.search_cache.get("first").is_none());
    assert!(app.state.search_cache.get("second").is_none());
    let rows = wait_for_indexer_rows(&app, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let failed = rows
        .iter()
        .find(|row| row.outcome == "failed")
        .expect("the failed first source row");
    assert_eq!(failed.kind, "grab");
    assert_eq!(failed.indexer_id, Some(alpha_id));
    assert_eq!(failed.indexer_name, "Alpha");
    assert_eq!(failed.source, "interactive");
    let ok = rows
        .iter()
        .find(|row| row.outcome == "ok")
        .expect("the successful second source row");
    assert_eq!(ok.kind, "grab");
    assert_eq!(ok.indexer_id, Some(beta_id));
    assert_eq!(ok.indexer_name, "Beta");
    assert_eq!(ok.source, "interactive");
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn an_unclear_client_answer_stops_a_grouped_grab_after_one_attempt() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/second.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(0)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 500, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let alpha_id = app.add_named_indexer(&tracker, "alpha-key", "Alpha").await;
    let beta_id = app.add_named_indexer(&tracker, "beta-key", "Beta").await;
    app.add_client(&client).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let mut first = base.clone();
    first.indexer_id = alpha_id;
    first.indexer_name = "Alpha".into();
    first.group = vec!["first".into(), "second".into()];
    let mut second = tracker_release(&base, beta_id, "Beta", "/dl/second.torrent", &tracker);
    second.group = first.group.clone();
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("second".into(), second);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert!(rows.is_empty(), "{rows:?}");
    let history = wait_for_indexer_rows(&app, 1).await;
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0].kind, "grab");
    assert_eq!(history[0].outcome, "failed");
    assert_eq!(history[0].indexer_id, Some(alpha_id));
    assert!(app.state.search_cache.get("first").is_some());
    assert!(app.state.search_cache.get("second").is_some());
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn a_manual_grab_does_not_switch_to_another_release() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/missing.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/other.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(0)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let alpha_id = app.add_named_indexer(&tracker, "alpha-key", "Alpha").await;
    let beta_id = app.add_named_indexer(&tracker, "beta-key", "Beta").await;
    app.add_client(&client).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let mut first = tracker_release(&base, alpha_id, "Alpha", "/dl/missing.torrent", &tracker);
    first.group = vec!["first".into()];
    let mut other = tracker_release(&base, beta_id, "Beta", "/dl/other.torrent", &tracker);
    other.title = "The.Matrix.1999.720p.BluRay.x264-OTHER".into();
    other.guid = "guid:other".into();
    other.group = vec!["other".into()];
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("other".into(), other);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert!(rows.is_empty(), "{rows:?}");
    assert!(app.state.search_cache.get("first").is_some());
    assert!(app.state.search_cache.get("other").is_some());
    let history = wait_for_indexer_rows(&app, 1).await;
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0].outcome, "failed");
    assert_eq!(history[0].indexer_id, Some(alpha_id));
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn a_grab_stops_after_the_attempt_limit() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/missing.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .expect(5)
        .mount(&tracker)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let alpha_id = app.add_named_indexer(&tracker, "alpha-key", "Alpha").await;
    app.add_client(&client).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let group: Vec<String> = (0..6).map(|index| format!("source-{index}")).collect();
    for id in &group {
        let mut release =
            tracker_release(&base, alpha_id, "Alpha", "/dl/missing.torrent", &tracker);
        release.guid = format!("guid:{id}");
        release.group = group.clone();
        app.state.search_cache.insert(id.clone(), release);
    }
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "source-0" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    let rows = wait_for_indexer_rows(&app, 5).await;
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| row.kind == "grab" && row.outcome == "failed"),
        "{rows:?}"
    );
    assert!(app.state.search_cache.get("source-0").is_some());
    tracker.verify().await;
    client.verify().await;
}

#[tokio::test]
async fn a_grouped_grab_falls_back_to_the_next_source_after_a_client_refusal() {
    let server = MockServer::start().await;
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
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(415).set_body_string("no"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;

    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, "key").await;
    app.add_client(&server).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let mut first = base.clone();
    first.indexer_id = indexer_id;
    first.guid = "guid:first".into();
    first.group = vec!["first".into(), "second".into()];
    let mut second = base;
    second.indexer_id = indexer_id;
    second.guid = "guid:second".into();
    second.group = first.group.clone();
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("second".into(), second);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_download_id, HASH);
    server.verify().await;
}

#[tokio::test]
async fn a_usenet_grab_falls_back_to_the_next_source_after_a_client_refusal() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<?xml version=\"1.0\"?><nzb><file/></nzb>".to_vec(),
            "application/x-nzb",
        ))
        .expect(2)
        .mount(&tracker)
        .await;
    let sab = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("apikey", "sabkey"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&sab)
        .await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("apikey", "sabkey"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_1"],
        })))
        .expect(1)
        .mount(&sab)
        .await;

    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer_kind(&tracker, "key", "newznab").await;
    app.add_sab_client(&sab).await;
    let base = cached_release(movie_id, profile_id, true);
    let mut first = base.clone();
    first.indexer_id = indexer_id;
    first.protocol = "usenet".into();
    first.magnet_url = None;
    first.info_hash = None;
    first.download_url = Some(format!("{}/dl/1.nzb", tracker.uri()));
    first.guid = "guid:first".into();
    first.group = vec!["first".into(), "second".into()];
    let mut second = first.clone();
    second.guid = "guid:second".into();
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("second".into(), second);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], "SABnzbd_nzo_1");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_download_id, "SABnzbd_nzo_1");
    tracker.verify().await;
    sab.verify().await;
}

#[tokio::test]
async fn a_rejected_add_after_a_failed_listing_stops_the_grab() {
    let server = MockServer::start().await;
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
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500).set_body_string("listing failed"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&server)
        .await;

    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, "key").await;
    app.add_client(&server).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let mut first = base.clone();
    first.indexer_id = indexer_id;
    first.guid = "guid:first".into();
    first.group = vec!["first".into(), "second".into()];
    let mut second = base;
    second.indexer_id = indexer_id;
    second.guid = "guid:second".into();
    second.group = first.group.clone();
    app.state.search_cache.insert("first".into(), first);
    app.state.search_cache.insert("second".into(), second);

    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "first" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_rejected", "{reply}");
    assert!(app.state.search_cache.get("first").is_some());
    assert!(app.state.search_cache.get("second").is_some());
    assert!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    let rows = wait_for_indexer_rows(&app, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].outcome, "failed");
    server.verify().await;
}

#[tokio::test]
async fn pre_flight_skips_do_not_spend_the_attempt_budget() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, "key").await;
    app.add_client(&server).await;
    let base = cached_release(movie_id, movie_profile_id, true);
    let group: Vec<String> = (0..6).map(|index| format!("source-{index}")).collect();
    for index in 0..6 {
        let mut release = base.clone();
        release.indexer_id = indexer_id;
        release.guid = format!("guid:source-{index}");
        release.group = group.clone();
        if index < 5 {
            release.magnet_url = None;
            release.download_url = None;
            release.info_hash = None;
        }
        app.state.search_cache.insert(group[index].clone(), release);
    }
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "source-0" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(app.state.search_cache.get("source-0").is_none());
    assert!(app.state.search_cache.get("source-5").is_none());
    server.verify().await;
}

#[tokio::test]
async fn grab_sends_the_indexer_seed_goals_to_qbittorrent() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .and(body_string_contains(format!("hashes={HASH}")))
        .and(body_string_contains("ratioLimit=1.5"))
        .and(body_string_contains("seedingTimeLimit=90"))
        .and(body_string_contains("inactiveSeedingTimeLimit=-2"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&server, "key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "seedRatio": 1.5, "seedTimeMinutes": 90 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

#[tokio::test]
async fn grab_stores_the_feed_obligation_with_the_indexer_rules() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&server, "key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({
                "seedRatio": 2.0,
                "seedTimeMinutes": 90,
                "seedRule": "either"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    release.minimum_ratio = Some(1.0);
    release.minimum_seed_time_seconds = Some(1_000);
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    let obligation = db::downloads::stored_seed_obligation(&download)
        .obligation()
        .expect("stored obligation");
    assert_eq!(obligation.minimum_ratio, Some(2.0));
    assert_eq!(obligation.minimum_seed_time_seconds, Some(5_400));
    assert_eq!(obligation.rule, SeedRule::Either);
    assert_eq!(
        download.seed_obligation,
        Some(json!({
            "minimumRatio": 2.0,
            "minimumSeedTimeSeconds": 5400,
            "rule": "either"
        }))
    );
    server.verify().await;
}

#[tokio::test]
async fn grab_stores_the_definition_obligation_and_defaults_to_both() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&server, "key").await;
    let content = r#"id: tracker
name: Tracker
description: A tracker
language: en-US
type: private
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.category
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
    minimumratio:
      text: 2.0
    minimumseedtime:
      text: 172800
"#;
    db::definitions::sync(
        &app.state.db,
        Some(db::definitions::SourceInput {
            values: vec![db::definitions::Values {
                definition_id: "tracker".into(),
                name: "Tracker".into(),
                description: "A tracker".into(),
                schema_version: 11,
                source: db::definitions::CUSTOM.into(),
                content: content.into(),
                content_hash: "hash".into(),
                source_commit: None,
                replaces: Vec::new(),
            }],
            errors: Vec::new(),
        }),
        None,
    )
    .await
    .unwrap();
    let indexer = db::entities::indexers::Entity::find_by_id(indexer_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: db::entities::indexers::ActiveModel = indexer.into();
    active.definition_id = Set(Some("tracker".into()));
    active.update(&app.state.db).await.unwrap();
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(
        db::downloads::stored_seed_obligation(&download).obligation(),
        Some(SeedObligation {
            minimum_ratio: Some(2.0),
            minimum_seed_time_seconds: Some(172_800),
            rule: SeedRule::Both,
        })
    );
    server.verify().await;
}

#[tokio::test]
async fn an_existing_torrent_keeps_its_share_limits() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": CATEGORY,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&server, "key").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "seedRatio": 1.5, "seedTimeMinutes": 90 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

#[tokio::test]
async fn grab_without_seed_goals_leaves_the_client_global_rule() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    let indexer_id = app.add_indexer(&server, "key").await;
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.indexer_id = indexer_id;
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    server.verify().await;
}

#[tokio::test]
async fn grab_prefers_the_magnet_when_the_indexer_says_so() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(0)
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "preferMagnet": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = cached_release(movie_id, profile_id, true);
    release.indexer_id = indexer_id;
    release.download_url = Some(format!("{}/dl/1.torrent", tracker.uri()));
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    tracker.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn grab_fetches_the_torrent_file_when_the_indexer_prefers_no_magnet() {
    let tracker = MockServer::start().await;
    mount_tracker_file(&tracker, "/dl/1.torrent", V1_TORRENT).await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "preferMagnet": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = torrent_url_release(
        movie_id,
        profile_id,
        indexer_id,
        &format!("{}/dl/1.torrent", tracker.uri()),
    );
    release.magnet_url = Some(format!("magnet:?xt=urn:btih:{HASH}"));
    app.state.search_cache.insert("rel1".into(), release);
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], V1_HASH);
    tracker.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn a_refused_grab_gives_back_its_grab_reservation() {
    let server = MockServer::start().await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&server, "key").await;
    app.add_client(&server).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "grabLimit": 1, "grabLimitPeriod": "day" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut release = cached_release(movie_id, profile_id, true);
    release.indexer_id = indexer_id;
    app.state.search_cache.insert("rel1".into(), release);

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
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ CATEGORY: { "name": CATEGORY, "savePath": "/downloads" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&server)
        .await;
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_rejected", "{reply}");

    server.reset().await;
    mount_qbittorrent(&server, 200, 1).await;
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    server.verify().await;
}

#[tokio::test]
async fn concurrent_grabs_cannot_both_pass_the_grab_limit() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let folder = root_folders::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let second_movie = db::movies::create(
        &app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 604,
                imdb_id: None,
                title: "The Matrix Reloaded".into(),
                original_title: None,
                original_language: None,
                sort_title: "matrix reloaded".into(),
                year: 2003,
                overview: None,
                runtime: Some(138),
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder.id,
            folder_name: "The Matrix Reloaded (2003)".into(),
            monitored: true,
            minimum_availability: "released".into(),
        },
        &[profile.id],
        &[],
    )
    .await
    .unwrap();
    let indexer_id = app.add_indexer(&server, "key").await;
    app.add_client(&server).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "grabLimit": 1, "grabLimitPeriod": "hour" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mut first = cached_release(movie_id, profile_id, true);
    first.indexer_id = indexer_id;
    let mut second = cached_release(second_movie.model.id, second_movie.profiles[0].id, true);
    second.indexer_id = indexer_id;
    second.guid = "guid:reloaded".into();
    second.title = "The.Matrix.Reloaded.2003.1080p.BluRay".into();
    second.info_hash = Some(HASH2.to_owned());
    second.magnet_url = Some(format!("magnet:?xt=urn:btih:{HASH2}&dn=reloaded"));
    app.state.search_cache.insert("rel1".into(), first);
    app.state.search_cache.insert("rel2".into(), second);
    let (one, two) = tokio::join!(
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel1" }))),
        app.owner(Method::POST, GRAB, Some(json!({ "id": "rel2" }))),
    );
    let statuses = [one.0, two.0];
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        1,
        "{one:?} {two:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
            .count(),
        1,
        "{one:?} {two:?}"
    );
    let refused = if one.0 == StatusCode::TOO_MANY_REQUESTS {
        &one.1
    } else {
        &two.1
    };
    assert_eq!(refused["code"], "indexer_grab_limit");
    assert_eq!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    server.verify().await;
}

#[tokio::test]
async fn the_request_timeout_bounds_the_release_download() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent")
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&tracker)
        .await;
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 0).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, profile_id) = app.seed_movie().await;
    let indexer_id = app.add_indexer(&tracker, "key").await;
    app.add_client(&server).await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "preferMagnet": false, "requestTimeoutSeconds": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = torrent_url_release(
        movie_id,
        profile_id,
        indexer_id,
        &format!("{}/dl/1.torrent", tracker.uri()),
    );
    app.state.search_cache.insert("rel1".into(), release);
    let started = Instant::now();
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_download_failed", "{reply}");
    assert!(
        elapsed < Duration::from_secs(4),
        "the grab took {elapsed:?}"
    );
    server.verify().await;
}
