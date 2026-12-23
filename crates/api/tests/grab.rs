//! Sending a searched release to a download client (docs/05-api.md,
//! docs/06-state-machines.md).
use std::time::Duration;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{history, movie_tags, quality_profiles, root_folders, tags};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::search::{CachedRelease, CachedTarget, SearchCache};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const GRAB: &str = "/api/v1/releases/grab";
const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";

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

/// A release the client must fetch itself: a torrent URL and no magnet
/// link, so the add call reports no hash.
fn torrent_url_release(movie_id: i32, movie_profile_id: i32) -> CachedRelease {
    let mut release = cached_release(movie_id, movie_profile_id, true);
    release.magnet_url = None;
    release.download_url = Some("https://tracker.example.org/dl/1.torrent".into());
    release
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
    }
}

#[tokio::test]
async fn grab_sends_the_release_with_the_client_category_and_records_it() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let client_id = app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        cached_release(movie_id, movie_profile_id, true),
    );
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
    let entries = history::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].event, "grabbed");
    assert_eq!(entries[0].movie_id, Some(movie_id));
    // The id is consumed: a grab is not repeated by accident.
    assert!(app.state.search_cache.get("rel1").is_none());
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
            languages: Vec::new(),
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
            languages: Vec::new(),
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

/// The same release grabbed for a second profile of the movie: the insert
/// fails on the unique (client, hash), and the client item — now the first
/// download's — is not taken back.
#[tokio::test]
async fn a_second_profile_grab_of_the_same_release_leaves_the_client_item() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 2).await;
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
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1,
        "only the first profile's download is recorded"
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

/// A torrent URL grab: qBittorrent reports no hash and the torrent shows up
/// in the category only on the second listing, under an internal name that
/// differs from the release title. The known info hash finds it.
#[tokio::test]
async fn a_torrent_url_grab_finds_the_torrent_on_a_later_listing() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server, 200, 1).await;
    info_sequence(
        &server,
        json!([]),
        1,
        json!([{
            "hash": HASH,
            "name": "Different Internal Name",
            "category": CATEGORY,
        }]),
    )
    .await;
    let app = App::new(SearchCache::new()).await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    app.add_client(&server).await;
    app.state.search_cache.insert(
        "rel1".into(),
        torrent_url_release(movie_id, movie_profile_id),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["clientDownloadId"], HASH);
    let download = db::downloads::find(&app.state.db, reply["downloadId"].as_i64().unwrap() as i32)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(download.state, "queued");
    assert_eq!(download.client_download_id, HASH);
    server.verify().await;
}

/// A torrent URL grab whose torrent never appears in the category fails
/// with no download row, and the cached release stays usable for a retry.
#[tokio::test]
async fn a_torrent_url_grab_that_never_appears_fails_and_records_nothing() {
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
    app.state.search_cache.insert(
        "rel1".into(),
        torrent_url_release(movie_id, movie_profile_id),
    );
    let (status, reply) = app
        .owner(Method::POST, GRAB, Some(json!({ "id": "rel1" })))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "release_torrent_missing");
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
