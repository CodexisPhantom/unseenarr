//! Integration tests for `GET /api/v1/queue` and `DELETE /api/v1/queue/{id}` (issue #63).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{quality_profiles, role_permissions, roles, root_folders, user_roles};
use db::movies::{Metadata, NewMovie};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const TORRENT_HASH: &str = "8c212779b4abde7c6bc608063a0d008b7e40ce32";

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
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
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

    async fn owner(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, uri, Some(&self.owner), body).await;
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

    async fn seed_movie(&self) -> i32 {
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
        db::movies::create(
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
                root_folder_id: folder.id,
                folder_name: "The Matrix (1999)".into(),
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

    async fn create_qb_client(&self, base_url: &str) -> i32 {
        let (status, body) = self
            .owner(
                Method::POST,
                "/api/v1/download-clients",
                Some(json!({
                    "name": "qBit",
                    "kind": "qbittorrent",
                    "url": base_url,
                    "username": "admin",
                    "password": "pw",
                    "category": "radarr",
                    "enabled": true,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_i64().unwrap() as i32
    }

    /// Seeds a root folder at `path` and a monitored movie with one profile, so
    /// an import writes into a temporary directory.
    async fn seed_movie_in(&self, path: &str) -> (i32, i32) {
        let folder = root_folders::ActiveModel {
            path: Set(path.into()),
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
            NewMovie {
                metadata: Metadata {
                    tmdb_id: 900_000 + folder.id,
                    imdb_id: None,
                    title: format!("The Matrix Reloaded {}", folder.id),
                    original_title: None,
                    original_language: None,
                    sort_title: format!("matrix reloaded {}", folder.id),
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
        (
            movie.model.id,
            movie.profiles.first().map(|profile| profile.id).unwrap(),
        )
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

async fn mount_qb_torrents(
    server: &MockServer,
    progress: f64,
    dlspeed: i64,
    eta: i64,
    state: &str,
) {
    let payload = json!([
        {
            "hash": TORRENT_HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": "radarr",
            "state": state,
            "progress": progress,
            "size": 10_000_000_000_i64,
            "amount_left": 5_000_000_000_i64,
            "dlspeed": dlspeed,
            "eta": eta
        }
    ]);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(payload))
        .mount(server)
        .await;
}

#[tokio::test]
async fn queue_enforces_permissions() {
    let app = App::new().await;
    let no_perms = app.member("none@example.com", &[]).await;
    let reader = app.member("reader@example.com", &["queue:read"]).await;

    let (status, _, _) = app.send(Method::GET, "/api/v1/queue", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = app
        .send(Method::GET, "/api/v1/queue", Some(&no_perms), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:read");

    let (status, _, body) = app
        .send(Method::GET, "/api/v1/queue", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    let (status, _, body) = app
        .send(Method::DELETE, "/api/v1/queue/1", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:manage");
}

#[tokio::test]
async fn list_queue_merges_live_qbittorrent_progress() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.42, 12_500_000, 320, "downloading").await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;

    let download = db::downloads::create(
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

    let (status, body) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], download.id);
    assert_eq!(items[0]["movieTitle"], "The Matrix");
    assert_eq!(items[0]["movieYear"], 1999);
    assert_eq!(items[0]["downloadClientName"], "qBit");
    assert_eq!(items[0]["progress"], 0.42);
    assert_eq!(items[0]["speed"], 12_500_000);
    assert_eq!(items[0]["eta"], 320);
    assert_eq!(items[0]["state"], "downloading");
}

#[tokio::test]
async fn delete_queue_item_removes_from_mocked_qbittorrent_and_blocklists() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.5, 1_000_000, 120, "downloading").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(TORRENT_HASH))
        .and(body_string_contains("deleteFiles=true"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;

    let download = db::downloads::create(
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
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let mut rx = app.state.events.subscribe();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=true&blocklist=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // The queue is now empty.
    let (status, body) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    // The release was added to the blocklist.
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");

    // An SSE `download.state` event was published.
    let event = rx.try_recv().expect("expected download.state event");
    assert_eq!(event.kind, "download.state");
    assert_eq!(
        event.data,
        json!({
            "id": download.id,
            "oldState": "downloading",
            "newState": "removed",
        })
    );

    // Deleting the same item again returns 404.
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_queue_item_can_skip_client_and_blocklist() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;

    let download = db::downloads::create(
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
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=false&blocklist=false",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert!(blocked.is_empty());
}

#[tokio::test]
async fn delete_queue_item_removes_a_failed_import_and_blocklists() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import-remove".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=false&blocklist=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let stored = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "removed");
    let blocked = db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");
}

#[tokio::test]
async fn retry_imports_a_download_after_its_source_path_appears() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let source = library.path().join("The.Matrix.Reloaded.2003.1080p.mkv");
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import".into(),
            release_title: "The.Matrix.Reloaded.2003.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));

    let (status, queue) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let item = queue
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == download.id)
        .expect("failed download in the queue");
    assert_eq!(item["state"], "importFailed");
    assert_eq!(item["failureReason"], "pathMissing");
    assert!(
        item["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "{item}"
    );
    // An import failure is not blocklisted: the release stays grabbable
    // after a manual retry.
    assert!(
        db::downloads::list_blocklist_for_movie(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );

    std::fs::write(&source, b"movie").unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/retry", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "imported", "{reply}");
    assert!(reply["error"].is_null(), "{reply}");
    assert!(reply["failureReason"].is_null(), "{reply}");

    let after = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, "imported");
    assert!(after.error.is_none());
}

#[tokio::test]
async fn a_retried_import_that_fails_again_records_and_notifies_again() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&hook)
        .await;

    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/settings/notifications",
            Some(json!({
                "name": "Hooks",
                "kind": "webhook",
                "url": format!("{}/hook", hook.uri()),
                "events": ["failed"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let library = tempfile::tempdir().unwrap();
    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let source = library.path().join("The.Matrix.Reloaded.2003.1080p.mkv");
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-retry".into(),
            release_title: "The.Matrix.Reloaded.2003.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/retry", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "importFailed", "{reply}");

    let failures: Vec<_> = db::events::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "import.failed")
        .collect();
    assert_eq!(failures.len(), 2);
    assert!(failures.iter().all(|event| event.dedupe_key.is_none()));
    for event in &failures {
        assert_eq!(event.payload["downloadId"], json!(download.id));
        assert_eq!(event.actor, "system");
    }
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 2);
    let bodies = hook.received_requests().await.unwrap();
    assert_eq!(bodies.len(), 2);
    for request in bodies {
        let body: Value = request.body_json().unwrap();
        assert_eq!(body["event"], "failed");
        assert_eq!(body["downloadId"], json!(download.id));
    }
}

#[tokio::test]
async fn two_concurrent_retries_import_once() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let source = library.path().join("The.Matrix.Reloaded.2003.1080p.mkv");
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "racing-retry".into(),
            release_title: "The.Matrix.Reloaded.2003.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));
    std::fs::write(&source, b"movie").unwrap();

    let uri = format!("/api/v1/queue/{}/retry", download.id);
    let ((first, first_body), (second, second_body)) = tokio::join!(
        app.owner(Method::POST, &uri, None),
        app.owner(Method::POST, &uri, None)
    );
    let mut statuses = [first, second];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "{first_body} {second_body}"
    );
    let loser = if first == StatusCode::CONFLICT {
        &first_body
    } else {
        &second_body
    };
    assert_eq!(loser["code"], "not_import_failed", "{loser}");

    let after = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, "imported");
    assert!(after.error.is_none());
}

#[tokio::test]
async fn retry_refuses_a_download_that_did_not_fail_to_import() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "still-downloading".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/retry", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "not_import_failed");

    let (status, body) = app
        .owner(Method::POST, "/api/v1/queue/9999/retry", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_settings_read_error_leaves_the_download_waiting_to_import() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let retry = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "retry-settings-error".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    let matched = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "match-settings-error".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    app.state
        .db
        .execute_unprepared("DROP TABLE settings")
        .await
        .unwrap();

    for (path, body) in [
        (format!("/api/v1/queue/{}/retry", retry.id), None),
        (
            format!("/api/v1/queue/{}/match", matched.id),
            Some(json!({ "movieId": movie_id })),
        ),
    ] {
        let (status, reply) = app.owner(Method::POST, &path, body).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "internal", "{reply}");
    }
    for id in [retry.id, matched.id] {
        let stored = db::downloads::find(&app.state.db, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, "importFailed", "download {id}");
    }
}

#[tokio::test]
async fn retry_needs_queue_manage() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    let reader = app.member("reader@example.com", &["queue:read"]).await;

    let (status, _, body) = app
        .send(
            Method::POST,
            &format!("/api/v1/queue/{}/retry", download.id),
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:manage");
}

#[test]
fn every_failure_reason_has_a_code_and_a_readable_message() {
    use api::importer::FailureReason;

    for reason in FailureReason::ALL {
        assert!(!reason.code().is_empty());
        assert!(!reason.message().is_empty());
    }
    assert_eq!(
        FailureReason::of("not enough free space for 5 bytes: 0 available").code(),
        "diskFull"
    );
    assert_eq!(
        FailureReason::of("the target /movies/a.mkv already exists").code(),
        "collision"
    );
    assert_eq!(
        FailureReason::of("/downloads/x holds no movie video file").code(),
        "noVideo"
    );
    assert_eq!(
        FailureReason::of("/downloads/x: No such file or directory (os error 2)").code(),
        "pathMissing"
    );
    assert_eq!(
        FailureReason::of("The system cannot find the file specified. (os error 2)").code(),
        "pathMissing"
    );
    assert_eq!(
        FailureReason::of("no match for the download in the library").code(),
        "noMatch"
    );
    assert_eq!(FailureReason::of("something else").code(), "other");
}

#[tokio::test]
async fn match_points_a_failed_download_at_another_movie_and_imports_it() {
    let app = App::new().await;
    let wrong = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let (wrong_movie, wrong_profile) = app.seed_movie_in(&wrong.path().to_string_lossy()).await;
    let (right_movie, _) = app.seed_movie_in(&right.path().to_string_lossy()).await;
    let source = wrong.path().join("Some.Other.Movie.2019.1080p.mkv");
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id: wrong_movie,
            movie_profile_id: Some(wrong_profile),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "wrong-match".into(),
            release_title: "Some.Other.Movie.2019.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));
    std::fs::write(&source, b"movie").unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/match", download.id),
            Some(json!({ "movieId": right_movie })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "imported", "{reply}");

    let after = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.movie_id, Some(right_movie));

    let (status, queue) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert!(
        !queue
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == download.id),
        "the imported download leaves the queue: {queue}"
    );
}

#[tokio::test]
async fn match_needs_queue_manage() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    let reader = app.member("reader@example.com", &["queue:read"]).await;

    let (status, _, body) = app
        .send(
            Method::POST,
            &format!("/api/v1/queue/{}/match", download.id),
            Some(&reader),
            Some(json!({ "movieId": movie_id })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:manage");
}

#[tokio::test]
async fn match_refuses_a_download_that_did_not_fail_to_import() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "still-downloading".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/match", download.id),
            Some(json!({ "movieId": movie_id })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "not_import_failed");
}

#[tokio::test]
async fn retry_refreshes_the_content_path_from_the_client() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc123; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let stale = downloads.path().join("incomplete.mkv");
    let moved = downloads.path().join("complete.mkv");
    std::fs::write(&moved, b"movie").unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": TORRENT_HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": "radarr",
            "state": "uploading",
            "progress": 1.0,
            "size": 10_000_000_000_i64,
            "amount_left": 0,
            "dlspeed": 0,
            "eta": 0,
            "content_path": moved.to_string_lossy(),
        }])))
        .expect(1)
        .mount(&server)
        .await;

    let (movie_id, profile_id) = app.seed_movie_in(&library.path().to_string_lossy()).await;
    let client_id = app.create_qb_client(&server.uri()).await;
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
            size: 5,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &stale.to_string_lossy())
        .await
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/retry", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "imported", "{reply}");
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "imported");
    assert_eq!(
        row.content_path.as_deref(),
        Some(moved.to_string_lossy().as_ref())
    );
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert!(
        library
            .path()
            .join("The Matrix Reloaded (2003)")
            .join("complete.mkv")
            .exists()
    );
    server.verify().await;
}

#[tokio::test]
async fn delete_queue_item_leaves_a_client_item_shared_with_an_imported_download() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let imported = db::downloads::create(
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
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
    let active = db::downloads::create(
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
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}", active.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, active.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    assert_eq!(
        db::downloads::find(&app.state.db, imported.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "imported"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    let data = entries[0].data.as_ref().expect("queue.removed payload");
    assert_eq!(data["removeFromClient"], false);
    assert_eq!(data["removeFromClientRequested"], true);
    assert_eq!(data["clientItemKept"], true);
    server.verify().await;
}

#[tokio::test]
async fn delete_queue_item_removes_a_new_torrent_after_an_old_imported_download() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.5, 1_000_000, 120, "downloading").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(TORRENT_HASH))
        .and(body_string_contains("deleteFiles=true"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let imported = db::downloads::create(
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
            state: "imported".into(),
        },
    )
    .await
    .unwrap();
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
            state: "downloading".into(),
        },
        true,
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}", active.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, active.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    assert_eq!(
        db::downloads::find(&app.state.db, imported.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "imported"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    let data = entries[0].data.as_ref().expect("queue.removed payload");
    assert_eq!(data["removeFromClient"], true);
    assert_eq!(data["clientItemKept"], false);
    server.verify().await;
}

#[tokio::test]
async fn delete_queue_item_without_a_client_does_not_keep_a_client_item() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "no-client".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}?removeFromClient=true", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    let data = entries[0].data.as_ref().expect("queue.removed payload");
    assert_eq!(data["removeFromClient"], false);
    assert_eq!(data["removeFromClientRequested"], true);
    assert_eq!(data["clientItemKept"], false);
}

#[tokio::test]
async fn manual_removal_with_an_open_obligation_needs_confirmation_and_is_audited() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(172_800), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "open-obligation".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();

    let path = format!("/api/v1/queue/{}", download.id);
    let (status, body) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "seeding_obligation");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("minimum ratio 1.5"), "{detail}");
    assert!(
        detail.contains("minimum seed time 172800 seconds"),
        "{detail}"
    );
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "downloading"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    assert!(
        entries.is_empty(),
        "a refused removal is not recorded as removed"
    );

    let (status, body) = app
        .owner(Method::DELETE, &format!("{path}?confirm=true"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    let data = entries[0].data.as_ref().expect("queue.removed payload");
    assert_eq!(data["confirmed"], true);
    assert_eq!(data["seedObligationOpen"], true);
    assert_eq!(
        data["seedObligation"],
        json!({
            "minimumRatio": 1.5,
            "minimumSeedTimeSeconds": 172800,
            "rule": "both"
        })
    );
}

#[tokio::test]
async fn manual_removal_without_an_open_obligation_needs_no_confirmation() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": TORRENT_HASH,
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": "radarr",
            "state": "stoppedUP",
            "progress": 1.0,
            "ratio": 2.0,
            "seeding_time": 172_800,
            "ratio_limit": 1.0,
            "seeding_time_limit": -1,
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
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
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}?removeFromClient=false", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn manual_removal_with_a_corrupt_obligation_needs_confirmation() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "corrupt-obligation".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    let mut active: db::entities::downloads::ActiveModel = row.into();
    active.seed_obligation = Set(Some(json!({ "minimumRatio": "1.5" })));
    active.update(&app.state.db).await.unwrap();

    let path = format!("/api/v1/queue/{}", download.id);
    let (status, body) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "seeding_obligation");

    let (status, body) = app
        .owner(Method::DELETE, &format!("{path}?confirm=true"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    let (entries, _) = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("queue.removed".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    let data = entries[0].data.as_ref().expect("queue.removed payload");
    assert_eq!(data["confirmed"], true);
    assert_eq!(data["seedObligationOpen"], true);
}

#[tokio::test]
async fn confirmed_removal_with_client_deletes_the_torrent() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.5, 1_000_000, 120, "downloading").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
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
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();

    let query = format!("/api/v1/queue/{}?removeFromClient=true", download.id);
    let (status, body) = app.owner(Method::DELETE, &query, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = app
        .owner(Method::DELETE, &format!("{query}&confirm=true"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "removed"
    );
    server.verify().await;
}

#[tokio::test]
async fn confirmed_removal_with_an_unreachable_client_leaves_the_row() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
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
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=true&confirm=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "downloading"
    );
    server.verify().await;
}

#[tokio::test]
async fn deleting_a_queue_torrent_keeps_files_a_cross_seed_torrent_uses() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let other = "2222222222222222222222222222222222222222";
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": TORRENT_HASH,
                "name": "Shared",
                "category": "radarr",
                "state": "downloading",
                "progress": 0.5,
                "size": 10_000_000_000_i64,
                "content_path": "/downloads/Shared/Shared.mkv",
            },
            {
                "hash": other,
                "name": "Shared",
                "category": "radarr",
                "state": "uploading",
                "progress": 1.0,
                "size": 10_000_000_000_i64,
                "content_path": "/downloads/Shared/Shared.mkv",
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(TORRENT_HASH))
        .and(body_string_contains("deleteFiles=false"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains("deleteFiles=true"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let download = db::downloads::create(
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
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/queue/{}?removeFromClient=true", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    server.verify().await;
}

#[tokio::test]
async fn queue_removal_closes_seeding_rows_before_the_client_delete() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.5, 1_000_000, 120, "downloading").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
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
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();
    app.state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_seeding_met BEFORE UPDATE OF seeding_met ON downloads \
             WHEN NEW.seeding_met = 1 BEGIN SELECT RAISE(ABORT, 'met write failed'); END",
        )
        .await
        .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=true&confirm=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "downloading"
    );
    server.verify().await;
}

#[tokio::test]
async fn queue_removal_restores_seeding_state_when_the_client_delete_fails() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_qb_torrents(&server, 0.5, 1_000_000, 120, "downloading").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    let movie_id = app.seed_movie().await;
    let client_id = app.create_qb_client(&server.uri()).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7_200), SeedRule::Both).expect("obligation");
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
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
            state: "downloading".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();
    app.state
        .db
        .execute_unprepared(&format!(
            "UPDATE downloads SET seeding_seen = 0, seeding_met = 0, \
             seeding_alert = 'seeding_stopped' WHERE id = {}",
            download.id
        ))
        .await
        .unwrap();

    let (status, body) = app
        .owner(
            Method::DELETE,
            &format!(
                "/api/v1/queue/{}?removeFromClient=true&confirm=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "downloading");
    assert!(!row.seeding_seen);
    assert!(!row.seeding_met);
    assert_eq!(row.seeding_alert.as_deref(), Some("seeding_stopped"));
    server.verify().await;
}
