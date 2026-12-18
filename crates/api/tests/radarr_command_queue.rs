//! Radarr v3 compat `POST /command` and `GET /queue` (issue #79,
//! docs/14-compatibility.md section D): Seerr triggers `MoviesSearch`,
//! refreshes monitored downloads, and reads paged queue records with live
//! progress.

use std::time::Duration;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{
    downloads, quality_profiles, role_permissions, roles, root_folders, user_role_libraries,
    user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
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
        let router = router(state.clone());
        let mut app = Self {
            router,
            state,
            owner: String::new(),
            _dir: dir,
        };
        let (status, cookie, body) = app
            .send(
                Method::POST,
                "/api/v1/setup",
                None,
                None,
                Some(
                    json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        app.owner = cookie.expect("owner session cookie");
        app
    }

    /// Sends one request; returns status, session cookie (if any) and body.
    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        key: Option<&str>,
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
        if let Some(key) = key {
            request = request.header("X-Api-Key", key);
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
            .map(|v| v.to_str().unwrap())
            .find(|c| c.contains("session_token="))
            .map(|c| c.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn owner(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let (status, _, reply) = self
            .send(method, path, Some(&self.owner), None, Some(body))
            .await;
        (status, reply)
    }

    async fn with_key(
        &self,
        method: Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, reply) = self.send(method, path, None, Some(key), body).await;
        (status, reply)
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.member_scoped(email, permissions, None).await
    }

    /// Like `member`, but the role is scoped to `library_ids` only (`None`
    /// means all libraries).
    async fn member_scoped(
        &self,
        email: &str,
        permissions: &[&str],
        library_ids: Option<&[i32]>,
    ) -> String {
        self.state.policy.admit_next_signup(email);
        let (status, cookie, payload) = self
            .send(
                Method::POST,
                "/api/auth/sign-up/email",
                None,
                None,
                Some(json!({ "name": "Member", "email": email, "password": PASSWORD })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        let cookie = cookie.expect("member session cookie");
        let user_id = payload["user"]["id"].as_str().unwrap().to_owned();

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
            all_libraries: Set(library_ids.is_none()),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        if let Some(library_ids) = library_ids {
            for library_id in library_ids {
                user_role_libraries::ActiveModel {
                    user_id: Set(user_id.clone()),
                    role_id: Set(role.id),
                    library_id: Set(*library_id),
                }
                .insert(&self.state.db)
                .await
                .unwrap();
            }
        }
        cookie
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let (status, _, reply) = self
            .send(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(cookie),
                None,
                Some(json!({ "name": "Seerr", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    /// A monitored, released movie with one profile and no file.
    async fn seed_movie(&self) -> i32 {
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
        self.seed_movie_in_root_folder(folder.id).await
    }

    /// The `seed_movie` movie, placed in the given root folder instead.
    async fn seed_movie_in_root_folder(&self, root_folder_id: i32) -> i32 {
        self.seed_movie_with_tmdb(root_folder_id, 603, "The Matrix")
            .await
    }

    async fn seed_movie_with_tmdb(&self, root_folder_id: i32, tmdb_id: i32, title: &str) -> i32 {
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
                    imdb_id: None,
                    title: title.into(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_ascii_lowercase(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: Some("2020-01-01".into()),
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id,
                folder_name: format!("{title} (1999)"),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap()
        .model
        .id
    }

    async fn seed_download(
        &self,
        movie_id: i32,
        client_id: Option<i32>,
        client_download_id: &str,
        state: &str,
        size: i64,
        error: Option<&str>,
    ) -> i32 {
        let row = db::downloads::create(
            &self.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: client_id,
                client_download_id: client_download_id.into(),
                release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
                quality_id: 7,
                custom_format_score: 0,
                size,
                state: state.into(),
            },
        )
        .await
        .unwrap();
        if let Some(error) = error {
            let mut model: downloads::ActiveModel = row.clone().into();
            model.error = Set(Some(error.into()));
            model.update(&self.state.db).await.unwrap();
        }
        row.id
    }

    async fn add_client(&self, server: &MockServer) -> i32 {
        self.add_client_named(server, "Local").await
    }

    async fn add_client_named(&self, server: &MockServer, name: &str) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/download-clients",
                json!({
                    "name": name,
                    "url": server.uri(),
                    "password": "good",
                    "category": CATEGORY,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn download_state(&self, id: i32) -> String {
        db::downloads::find(&self.state.db, id)
            .await
            .unwrap()
            .unwrap()
            .state
    }

    async fn downloads(&self) -> Vec<downloads::Model> {
        downloads::Entity::find().all(&self.state.db).await.unwrap()
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

async fn mount_indexer(server: &MockServer) {
    mount_indexer_expecting(server, 1).await;
}

async fn mount_indexer_expecting(server: &MockServer, movie_searches: u64) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    let feed = format!(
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
    );
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&feed))
        .expect(movie_searches)
        .mount(server)
        .await;
}

async fn movie_search_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.query().unwrap_or_default().contains("t=movie"))
        .count()
}

async fn torrent_list_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/info")
        .count()
}

async fn mount_qb_login_and_categories(server: &MockServer) {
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
}

async fn mount_qb_torrents(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn torrent_json(progress: f64, state: &str, eta: i64) -> Value {
    json!([{
        "hash": HASH,
        "name": "The.Matrix.1999.1080p.BluRay.x264-GRP",
        "category": CATEGORY,
        "state": state,
        "progress": progress,
        "size": 10_000_000_000_i64,
        "amount_left": 5_000_000_000_i64,
        "dlspeed": 1_000_000,
        "eta": eta,
    }])
}

#[tokio::test]
async fn movies_search_triggers_a_search_in_unseenarr() {
    let indexer = MockServer::start().await;
    mount_indexer(&indexer).await;
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&client)
        .await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            json!({ "name": "Alpha", "url": indexer.uri(), "apiKey": "indexer-key" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    app.add_client(&client).await;

    // A key holding only `search:run` may search (the per-command permission).
    let cookie = app.member("search@example.com", &["search:run"]).await;
    let key = app.create_key(&cookie, &["search:run"]).await;

    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [movie_id] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["name"], "MoviesSearch");
    assert_eq!(reply["commandName"], "Movies Search");
    assert_eq!(reply["status"], "queued");

    // The search runs in a spawned task; wait for the grab it makes.
    for _ in 0..100 {
        if !app.downloads().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let rows = app.downloads().await;
    assert_eq!(rows.len(), 1, "search should have grabbed one release");
    assert!(rows[0].release_title.contains("The.Matrix.1999"));
}

#[tokio::test]
async fn refresh_monitored_downloads_polls_client_and_unknown_command_is_501() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let client_id = app.add_client(&client).await;
    let download_id = app
        .seed_download(
            movie_id,
            Some(client_id),
            HASH,
            "queued",
            10_000_000_000,
            None,
        )
        .await;

    // A key holding only `queue:read` may refresh (the per-command permission).
    let cookie = app.member("queue@example.com", &["queue:read"]).await;
    let key = app.create_key(&cookie, &["queue:read"]).await;

    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "RefreshMonitoredDownloads" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["name"], "RefreshMonitoredDownloads");
    assert_eq!(reply["commandName"], "Refresh Monitored Downloads");
    assert_eq!(reply["status"], "queued");

    for _ in 0..100 {
        if app.download_state(download_id).await == "downloading" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(app.download_state(download_id).await, "downloading");

    // The wrong per-command permission is a 403 naming the missing one.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [movie_id] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "search:run");

    // Any other command name returns the logged 501 JSON.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "RescanMovie" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{reply}");
    assert_eq!(
        reply,
        json!({
            "message": "Not implemented",
            "method": "POST",
            "path": "/radarr/api/v3/command",
        })
    );
}

#[tokio::test]
async fn command_permissions_are_checked_per_command_name() {
    let app = App::new().await;
    let cookie = app
        .member("both@example.com", &["search:run", "queue:read"])
        .await;
    let search_key = app.create_key(&cookie, &["search:run"]).await;
    let queue_key = app.create_key(&cookie, &["queue:read"]).await;
    let none_key = app.create_key(&cookie, &[]).await;

    // `search:run` alone searches but may not refresh.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &search_key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &search_key,
            Some(json!({ "name": "RefreshMonitoredDownloads" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "queue:read");

    // `queue:read` alone refreshes but may not search.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &queue_key,
            Some(json!({ "name": "RefreshMonitoredDownloads" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &queue_key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "search:run");

    // Neither permission is refused at the route gate.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &none_key,
            Some(json!({ "name": "RefreshMonitoredDownloads" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
}

#[tokio::test]
async fn compat_queue_returns_paged_records_with_live_progress() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let client_id = app.add_client(&client).await;
    let downloading = app
        .seed_download(
            movie_id,
            Some(client_id),
            HASH,
            "downloading",
            10_000_000_000,
            None,
        )
        .await;
    // Give the downloading row a stored custom-format score.
    {
        let row = db::downloads::find(&app.state.db, downloading)
            .await
            .unwrap()
            .unwrap();
        let mut model: downloads::ActiveModel = row.into();
        model.custom_format_score = Set(25);
        model.update(&app.state.db).await.unwrap();
    }
    let paused = app
        .seed_download(
            movie_id,
            None,
            "paused-hash",
            "paused",
            10_000_000_000,
            None,
        )
        .await;
    let import_failed = app
        .seed_download(
            movie_id,
            None,
            "failed-import-hash",
            "importFailed",
            10_000_000_000,
            Some("no video files found"),
        )
        .await;

    let cookie = app.member("queue2@example.com", &["queue:read"]).await;
    let key = app.create_key(&cookie, &["queue:read"]).await;

    // One page sorted by time left: the downloading record (eta 120) is first.
    let (status, reply) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/queue?page=1&pageSize=2&sortKey=timeleft&sortDirection=ascending",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["page"], 1);
    assert_eq!(reply["pageSize"], 2);
    assert_eq!(reply["totalRecords"], 3);
    assert_eq!(reply["sortKey"], "timeleft");
    assert_eq!(reply["sortDirection"], "ascending");
    let records = reply["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);

    // All three records on one page, found by id, carry the state mapping.
    let (status, all) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/queue?page=1&pageSize=10&sortKey=timeleft&sortDirection=ascending",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let all = all["records"].as_array().unwrap();
    assert_eq!(all.len(), 3);
    let by_id = |id: i32| {
        all.iter()
            .find(|record| record["id"] == id)
            .unwrap_or_else(|| panic!("queue record {id} missing"))
    };

    let live = by_id(downloading);
    assert_eq!(live["movieId"], movie_id);
    assert_eq!(live["movie"]["title"], "The Matrix");
    assert_eq!(live["status"], "downloading");
    assert_eq!(live["trackedDownloadStatus"], "ok");
    assert_eq!(live["trackedDownloadState"], "downloading");
    assert_eq!(live["size"].as_f64(), Some(10_000_000_000.0));
    assert_eq!(live["sizeleft"].as_f64(), Some(5_000_000_000.0));
    assert_eq!(live["timeleft"], "00:02:00");
    assert_eq!(live["downloadId"], HASH);
    assert_eq!(live["protocol"], "torrent");
    assert_eq!(live["downloadClient"], "Local");
    assert_eq!(live["customFormatScore"], 25);
    assert!(!live["estimatedCompletionTime"].is_null());

    let paused_record = by_id(paused);
    assert_eq!(paused_record["status"], "paused");
    assert_eq!(paused_record["trackedDownloadStatus"], "ok");
    assert_eq!(paused_record["trackedDownloadState"], "downloading");
    assert_eq!(paused_record["sizeleft"].as_f64(), Some(10_000_000_000.0));

    let failed = by_id(import_failed);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["trackedDownloadStatus"], "error");
    assert_eq!(failed["trackedDownloadState"], "importBlocked");
    assert_eq!(failed["sizeleft"].as_f64(), Some(0.0));
    assert!(!failed["errorMessage"].as_str().unwrap().is_empty());
    assert_eq!(failed["statusMessages"][0]["title"], "Import failed");

    // The second page holds the remaining record; pages do not overlap.
    let (status, page2) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/queue?page=2&pageSize=2",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["totalRecords"], 3);
    assert_eq!(page2["records"].as_array().unwrap().len(), 1);

    // A key without `queue:read` is refused, and a bad page is a 400 array.
    let none_key = app.create_key(&cookie, &[]).await;
    let (status, reply) = app
        .with_key(Method::GET, "/radarr/api/v3/queue", &none_key, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "queue:read");

    let (status, reply) = app
        .with_key(Method::GET, "/radarr/api/v3/queue?page=0", &key, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply[0]["propertyName"], "page");
}

#[tokio::test]
async fn movies_search_skips_movie_outside_key_scope_and_unresolvable_library() {
    let indexer = MockServer::start().await;
    mount_indexer_expecting(&indexer, 0).await;
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&client)
        .await;

    let app = App::new().await;
    let library_a = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let library_b = db::libraries::create(&app.state.db, "Library B".into())
        .await
        .unwrap()
        .library
        .id;
    let folder_b =
        db::root_folders::create_in_library(&app.state.db, "/movies-b".into(), library_b)
            .await
            .unwrap();
    let movie_b = app.seed_movie_in_root_folder(folder_b.id).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            json!({ "name": "Alpha", "url": indexer.uri(), "apiKey": "indexer-key" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    app.add_client(&client).await;

    // A key with `search:run` scoped to library A only.
    let cookie = app
        .member_scoped(
            "scoped-search@example.com",
            &["search:run"],
            Some(&[library_a]),
        )
        .await;
    let key = app.create_key(&cookie, &["search:run"]).await;

    // Library B is outside the key's scope: the command is accepted (the
    // queued response does not reveal the skip) but no search starts.
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [movie_b] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["name"], "MoviesSearch");
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        movie_search_requests(&indexer).await,
        0,
        "a key scoped to library A must not search a movie in library B"
    );
    assert!(
        app.downloads().await.is_empty(),
        "a key scoped to library A must not grab a movie in library B"
    );

    // Fail closed when the movie's library cannot be resolved at all: remove
    // the root folder row so the lookup finds no library. `foreign_keys` is
    // per pooled connection, so retry until the delete lands on a connection
    // where it is off.
    let mut orphaned = false;
    for _ in 0..16 {
        app.state
            .db
            .execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .unwrap();
        let deleted = app
            .state
            .db
            .execute_unprepared(&format!(
                "DELETE FROM root_folders WHERE id = {}",
                folder_b.id
            ))
            .await;
        if deleted.is_ok() {
            orphaned = true;
            break;
        }
    }
    app.state
        .db
        .execute_unprepared("PRAGMA foreign_keys = ON")
        .await
        .unwrap();
    assert!(orphaned, "test setup: could not remove root folder B");
    assert_eq!(
        db::libraries::library_of_root_folder(&app.state.db, folder_b.id)
            .await
            .unwrap(),
        None,
        "test setup: library lookup must not resolve"
    );

    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [movie_b] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["name"], "MoviesSearch");
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        movie_search_requests(&indexer).await,
        0,
        "an unresolvable library must fail closed, not start a search"
    );
    assert!(
        app.downloads().await.is_empty(),
        "an unresolvable library must fail closed, not grab a release"
    );
}

#[tokio::test]
async fn movies_search_caps_the_number_of_movies_per_command() {
    let indexer = MockServer::start().await;
    mount_indexer_expecting(&indexer, 1).await;

    let app = App::new().await;
    let first = app.seed_movie().await;
    let folder = root_folders::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .id;
    let second = app
        .seed_movie_with_tmdb(folder, 604, "The Second Movie")
        .await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            json!({ "name": "Alpha", "url": indexer.uri(), "apiKey": "indexer-key" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let key = app.create_key(&app.owner, &["search:run"]).await;
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [first, second] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    for _ in 0..100 {
        if movie_search_requests(&indexer).await >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        movie_search_requests(&indexer).await,
        1,
        "the run limit must cap MoviesSearch at one movie"
    );
}

#[tokio::test]
async fn compat_queue_reuses_live_status_within_the_refresh_interval() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let client_id = app.add_client(&client).await;
    app.seed_download(
        movie_id,
        Some(client_id),
        HASH,
        "downloading",
        10_000_000_000,
        None,
    )
    .await;
    let key = app.create_key(&app.owner, &["queue:read"]).await;

    for _ in 0..2 {
        let (status, reply) = app
            .with_key(Method::GET, "/radarr/api/v3/queue", &key, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["records"].as_array().unwrap().len(), 1, "{reply}");
    }
    assert_eq!(
        torrent_list_requests(&client).await,
        1,
        "a second queue read inside the interval must reuse the cached live status"
    );

    db::settings::set_i64(
        &app.state.db,
        api::downloads::COMPAT_REFRESH_INTERVAL_KEY,
        0,
    )
    .await
    .unwrap();
    let (status, reply) = app
        .with_key(Method::GET, "/radarr/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        torrent_list_requests(&client).await,
        2,
        "zero turns the queue live-status cache off"
    );
}

#[tokio::test]
async fn compat_queue_cache_invalidates_when_a_download_client_changes() {
    let first = MockServer::start().await;
    mount_qb_login_and_categories(&first).await;
    mount_qb_torrents(&first, torrent_json(0.5, "downloading", 120)).await;
    let second = MockServer::start().await;
    mount_qb_login_and_categories(&second).await;
    mount_qb_torrents(&second, torrent_json(0.75, "downloading", 60)).await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let client_id = app.add_client(&first).await;
    app.seed_download(
        movie_id,
        Some(client_id),
        HASH,
        "downloading",
        10_000_000_000,
        None,
    )
    .await;
    let key = app.create_key(&app.owner, &["queue:read"]).await;

    let (status, reply) = app
        .with_key(Method::GET, "/radarr/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["records"][0]["sizeleft"].as_f64(),
        Some(5_000_000_000.0),
        "{reply}"
    );

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/download-clients/{client_id}"),
            json!({ "url": second.uri() }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, reply) = app
        .with_key(Method::GET, "/radarr/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["records"][0]["sizeleft"].as_f64(),
        Some(2_500_000_000.0),
        "a changed client must not reuse the old cached statuses: {reply}"
    );
    assert_eq!(torrent_list_requests(&second).await, 1);
    assert_eq!(torrent_list_requests(&first).await, 1);
}

#[tokio::test]
async fn compat_queue_slow_client_does_not_block_another_clients_request() {
    let slow = MockServer::start().await;
    mount_qb_login_and_categories(&slow).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(torrent_json(0.5, "downloading", 120))
                .set_delay(Duration::from_millis(1_000)),
        )
        .mount(&slow)
        .await;
    let fast = MockServer::start().await;
    mount_qb_login_and_categories(&fast).await;
    mount_qb_torrents(&fast, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let library_b = db::libraries::create(&app.state.db, "Library B".into())
        .await
        .unwrap()
        .library
        .id;
    let folder_b =
        db::root_folders::create_in_library(&app.state.db, "/movies-b".into(), library_b)
            .await
            .unwrap();
    let movie_b = app
        .seed_movie_with_tmdb(folder_b.id, 604, "The Scoped Movie")
        .await;
    let folder_a = db::root_folders::create(&app.state.db, "/movies-a".into())
        .await
        .unwrap();
    let movie_a = app
        .seed_movie_with_tmdb(folder_a.id, 603, "The Slow Movie")
        .await;

    let slow_id = app.add_client_named(&slow, "Slow").await;
    let fast_id = app.add_client_named(&fast, "Fast").await;
    app.seed_download(
        movie_a,
        Some(slow_id),
        HASH,
        "downloading",
        10_000_000_000,
        None,
    )
    .await;
    app.seed_download(
        movie_b,
        Some(fast_id),
        HASH,
        "downloading",
        10_000_000_000,
        None,
    )
    .await;

    let cookie = app
        .member_scoped(
            "fast-queue@example.com",
            &["queue:read"],
            Some(&[library_b]),
        )
        .await;
    let fast_key = app.create_key(&cookie, &["queue:read"]).await;
    let owner_key = app.create_key(&app.owner, &["queue:read"]).await;

    let slow_request = app.with_key(Method::GET, "/radarr/api/v3/queue", &owner_key, None);
    let fast_request = async {
        let mut seen = false;
        for _ in 0..200 {
            if slow.received_requests().await.is_some_and(|requests| {
                requests
                    .iter()
                    .any(|request| request.url.path() == "/api/v2/torrents/info")
            }) {
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(seen, "the slow client request never started");
        let started = std::time::Instant::now();
        let (status, body) = app
            .with_key(Method::GET, "/radarr/api/v3/queue", &fast_key, None)
            .await;
        (status, body, started.elapsed())
    };
    let ((slow_status, slow_body), (fast_status, fast_body, fast_elapsed)) =
        tokio::join!(slow_request, fast_request);
    assert_eq!(slow_status, StatusCode::OK, "{slow_body}");
    assert_eq!(fast_status, StatusCode::OK, "{fast_body}");
    let fast_records = fast_body["records"].as_array().unwrap();
    assert_eq!(fast_records.len(), 1, "{fast_body}");
    assert_eq!(fast_records[0]["movieId"], movie_b, "{fast_body}");
    assert!(
        fast_elapsed < Duration::from_millis(500),
        "the fast client request waited {fast_elapsed:?} for the slow client"
    );
}

#[tokio::test]
async fn refresh_monitored_downloads_is_rate_limited_by_the_refresh_interval() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let client_id = app.add_client(&client).await;
    let download_id = app
        .seed_download(
            movie_id,
            Some(client_id),
            HASH,
            "queued",
            10_000_000_000,
            None,
        )
        .await;
    let key = app.create_key(&app.owner, &["queue:read"]).await;

    for _ in 0..2 {
        let (status, reply) = app
            .with_key(
                Method::POST,
                "/radarr/api/v3/command",
                &key,
                Some(json!({ "name": "RefreshMonitoredDownloads" })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }
    for _ in 0..100 {
        if app.download_state(download_id).await == "downloading" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(app.download_state(download_id).await, "downloading");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        torrent_list_requests(&client).await,
        1,
        "a second refresh command inside the interval must not poll the client again"
    );

    db::settings::set_i64(
        &app.state.db,
        api::downloads::COMPAT_REFRESH_INTERVAL_KEY,
        0,
    )
    .await
    .unwrap();
    let (status, reply) = app
        .with_key(
            Method::POST,
            "/radarr/api/v3/command",
            &key,
            Some(json!({ "name": "RefreshMonitoredDownloads" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    for _ in 0..100 {
        if torrent_list_requests(&client).await >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        torrent_list_requests(&client).await,
        2,
        "zero turns the refresh floor off"
    );
}
