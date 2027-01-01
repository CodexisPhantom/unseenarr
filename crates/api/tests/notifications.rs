//! Notification targets and their delivery (issue #109, docs/04-database.md).
use std::fs;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{
    episodes, notification_deliveries, quality_profiles, role_permissions, roles, root_folders,
    seasons, shows, user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::search::{CachedRelease, SearchCache};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const TARGETS: &str = "/api/v1/settings/notifications";
const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";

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

    /// The cookie of a user whose role holds `permissions`.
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

    async fn add_target(&self, url: &str) -> Value {
        self.add_named_target("Hooks", "webhook", url).await
    }

    async fn add_named_target(&self, name: &str, kind: &str, url: &str) -> Value {
        let events: &[&str] = if kind == "radarr_webhook" || kind == "sonarr_webhook" {
            &["grabbed", "imported"]
        } else {
            &["grabbed", "imported", "failed"]
        };
        let (status, reply) = self
            .owner(
                Method::POST,
                TARGETS,
                Some(json!({
                    "name": name,
                    "kind": kind,
                    "url": url,
                    "events": events,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply
    }

    async fn profile(&self, name: &str) -> i32 {
        quality_profiles::ActiveModel {
            name: Set(name.into()),
            upgrade_allowed: Set(true),
            cutoff_quality_id: Set(31),
            items: Set(json!([])),
            language: Set("english".into()),
            min_format_score: Set(0),
            cutoff_format_score: Set(0),
            min_upgrade_format_score: Set(0),
            trash_id: Set(None),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap()
        .id
    }

    /// A movie with three profiles: one to grab, one to import, one to fail.
    async fn seed_movie(&self, library: &std::path::Path) -> (i32, Vec<i32>) {
        let folder = root_folders::ActiveModel {
            path: Set(library.to_string_lossy().to_string()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let first = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap()
            .id;
        let profiles = [
            first,
            self.profile("Import HD").await,
            self.profile("Fail HD").await,
        ];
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
            &profiles,
            &[],
        )
        .await
        .unwrap();
        let ids = movie.profiles.iter().map(|profile| profile.id).collect();
        (movie.model.id, ids)
    }

    /// A monitored show with season 1 holding three aired episodes.
    async fn seed_show(&self, library: &std::path::Path) -> (i32, Vec<i32>) {
        let folder = root_folders::ActiveModel {
            path: Set(library.to_string_lossy().to_string()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(78804)),
            tmdb_id: Set(Some(1399)),
            imdb_id: Set(Some("tt0944947".into())),
            metadata_provider: Set("tvdb".into()),
            title: Set("Example Show".into()),
            original_title: Set(None),
            sort_title: Set("example show".into()),
            year: Set(2026),
            overview: Set(None),
            runtime: Set(Some(60)),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            network: Set(None),
            poster_path: Set(None),
            season_folder: Set(true),
            root_folder_id: Set(folder.id),
            folder_name: Set("Example Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            refreshed_at: Set(None),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let profiles = db::profiles::list_for_kind(&self.state.db, db::profiles::SHOW)
            .await
            .unwrap();
        let profile = profiles
            .iter()
            .find(|profile| profile.name == "Any")
            .or_else(|| profiles.first())
            .expect("a show quality profile");
        db::shows::add_profile(&self.state.db, show.id, profile.id)
            .await
            .unwrap();
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let mut episode_ids = Vec::new();
        for number in 1..=3 {
            let episode = episodes::ActiveModel {
                show_id: Set(show.id),
                season_number: Set(1),
                episode_number: Set(number),
                title: Set(format!("Episode {number}")),
                air_date: Set(Some(format!("2026-01-{number:02}"))),
                runtime: Set(Some(60)),
                monitored: Set(true),
                added_at: Set(db::now()),
                updated_at: Set(db::now()),
                ..Default::default()
            }
            .insert(&self.state.db)
            .await
            .unwrap();
            episode_ids.push(episode.id);
        }
        (show.id, episode_ids)
    }

    async fn add_completed_show(
        &self,
        show_id: i32,
        episode_id: i32,
        hash: &str,
        release_title: &str,
        quality_id: i32,
        content: &std::path::Path,
    ) -> i32 {
        let profile_id = db::shows::profiles_of(&self.state.db, show_id)
            .await
            .unwrap()
            .first()
            .expect("the show profile")
            .id;
        let download = db::downloads::create_for_show(
            &self.state.db,
            db::downloads::NewShowDownload {
                show_profile_id: Some(profile_id),
                show_id,
                episode_ids: vec![episode_id],
                indexer_id: None,
                download_client_id: None,
                client_download_id: hash.into(),
                release_title: release_title.into(),
                quality_id,
                custom_format_score: 0,
                size: 5_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&self.state.db, download.id, &content.to_string_lossy())
            .await
            .unwrap();
        download.id
    }

    async fn add_completed(&self, movie_id: i32, profile_id: i32, hash: &str, content: &str) {
        let download = db::downloads::create(
            &self.state.db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profile_id),
                indexer_id: None,
                download_client_id: None,
                client_download_id: hash.into(),
                release_title: "The.Matrix.1999.2160p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&self.state.db, download.id, content)
            .await
            .unwrap();
    }
}

async fn mount_qbittorrent(server: &MockServer) {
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
        .expect(1)
        .mount(server)
        .await;
}

fn cached_release(movie_id: i32, movie_profile_id: i32) -> CachedRelease {
    CachedRelease {
        target: unseenarr_core::search::CachedTarget::Movie {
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
        accepted: true,
        group: Vec::new(),
    }
}

fn cached_tv_release(show_id: i32, episode_id: i32, quality_id: i32, title: &str) -> CachedRelease {
    CachedRelease {
        target: unseenarr_core::search::CachedTarget::Tv {
            show_id,
            episode_ids: vec![episode_id],
            quality_profile_id: 0,
            show_profile_id: None,
        },
        indexer_id: 1,
        indexer_name: "Alpha".to_owned(),
        guid: "guid:episode".to_owned(),
        title: title.to_owned(),
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
        download_url: None,
        magnet_url: Some(format!("magnet:?xt=urn:btih:{HASH}&dn={title}")),
        info_hash: Some(HASH.to_owned()),
        size: Some(5_000_000_000),
        quality_id,
        custom_format_score: 0,
        protocol: "torrent".to_owned(),
        accepted: true,
        group: Vec::new(),
    }
}

async fn hook_bodies(hook: &MockServer) -> Vec<Value> {
    hook.received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| request.body_json().unwrap())
        .collect()
}

#[tokio::test]
async fn crud_needs_settings_permissions() {
    let server = MockServer::start().await;
    let app = App::new().await;
    let url = format!("{}/hook", server.uri());

    let (status, _, _) = app.send(Method::GET, TARGETS, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let member = app.member("m@example.com", &["library:read"]).await;
    let (status, _, _) = app.send(Method::GET, TARGETS, Some(&member), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body = json!({ "name": "X", "url": url, "events": ["failed"] });
    let (status, _, _) = app
        .send(Method::POST, TARGETS, Some(&member), Some(body))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let created = app.add_target(&url).await;
    assert_eq!(created["hasUrl"], true);
    assert_eq!(created["urlMustBeReentered"], false);
    assert!(created.get("url").is_none(), "the URL is never returned");
    assert_eq!(created["events"], json!(["grabbed", "imported", "failed"]));
    let id = created["id"].as_i64().unwrap();

    let (status, list) = app.owner(Method::GET, TARGETS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(list[0].get("url").is_none());

    let (status, reply) = app
        .owner(
            Method::POST,
            TARGETS,
            Some(json!({ "name": "Hooks", "url": url, "events": ["failed"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "name_taken");
    for body in [
        json!({ "name": "A", "url": url, "events": ["deleted"] }),
        json!({ "name": "A", "url": url, "events": [] }),
        json!({ "name": "A", "kind": "email", "url": url, "events": ["failed"] }),
        json!({ "name": "A", "url": "nonsense", "events": ["failed"] }),
        json!({ "name": " ", "url": url, "events": ["failed"] }),
    ] {
        let (status, reply) = app.owner(Method::POST, TARGETS, Some(body.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body} {reply}");
    }

    let one = format!("{TARGETS}/{id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &one,
            Some(json!({ "name": "Renamed", "events": ["failed"], "enabled": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Renamed");
    assert_eq!(reply["events"], json!(["failed"]));
    assert_eq!(reply["enabled"], false);
    assert_eq!(reply["hasUrl"], true, "the URL is kept");

    let (status, _) = app.owner(Method::DELETE, &one, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::DELETE, &one, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, list) = app.owner(Method::GET, TARGETS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn a_grab_an_import_and_a_failure_each_notify_the_target_once() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(3)
        .mount(&hook)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client).await;

    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let (movie_id, profiles) = app.seed_movie(library.path()).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": client.uri(),
                "password": "good",
                "category": CATEGORY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, profiles[0]));
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rel1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
    fs::write(&source, b"movie").unwrap();
    app.add_completed(movie_id, profiles[1], "good", &source.to_string_lossy())
        .await;
    let missing = downloads.path().join("missing.mkv");
    app.add_completed(movie_id, profiles[2], "bad", &missing.to_string_lossy())
        .await;
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 1));

    assert_eq!(api::notifications::deliver_pending(&app.state).await, 3);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    let mut bodies: Vec<Value> = requests
        .iter()
        .map(|request| {
            assert_eq!(request.method.as_str(), "POST");
            assert_eq!(request.url.path(), "/hook");
            request.body_json().unwrap()
        })
        .collect();
    bodies.sort_by_key(|body| body["event"].as_str().unwrap().to_owned());
    let events: Vec<_> = bodies
        .iter()
        .map(|body| body["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["failed", "grabbed", "imported"]);
    let grabbed = &bodies[1];
    assert_eq!(grabbed["movieTitle"], "The Matrix");
    assert_eq!(grabbed["releaseTitle"], "The.Matrix.1999.1080p.BluRay");
    assert!(bodies[0]["message"].as_str().is_some_and(|m| !m.is_empty()));
    assert_eq!(bodies[2]["movieTitle"], "The Matrix");
    let left = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty(), "sent deliveries leave the queue");

    let events = db::events::list(&app.state.db).await.unwrap();
    let mut kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        ["import.completed", "import.failed", "release.grabbed"]
    );
    for event in &events {
        assert_eq!(event.payload["movieId"], json!(movie_id));
        if event.kind == "import.failed" {
            assert_eq!(event.dedupe_key, None);
        } else {
            assert!(
                event
                    .dedupe_key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("download:"))
            );
        }
    }
    for kind in ["import.completed", "import.failed"] {
        let event = events.iter().find(|event| event.kind == kind).unwrap();
        assert_eq!(event.actor, "system");
    }
    let grabbed = events
        .iter()
        .find(|event| event.kind == "release.grabbed")
        .unwrap();
    assert_ne!(grabbed.actor, "system");
}

#[tokio::test]
async fn emit_dedupes_the_event_and_does_not_queue_the_notification_twice() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;

    for _ in 0..2 {
        api::events::emit(
            &app.state,
            "release.grabbed",
            json!({ "movieId": 1, "releaseTitle": "The.Matrix.1999.1080p.BluRay" }),
            "user-1",
            Some("download:42"),
        )
        .await;
    }

    let events = db::events::list(&app.state.db).await.unwrap();
    assert_eq!(events.len(), 1);
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(body["event"], "grabbed");
}

#[tokio::test]
async fn a_failed_download_notifies_the_target() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&hook)
        .await;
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
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&client)
        .await;

    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _) = app.seed_movie(library.path()).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": client.uri(),
                "password": "good",
                "category": CATEGORY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let download = db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: reply["id"].as_i64().map(|id| id as i32),
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "failed");

    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(body["event"], "failed");
    assert_eq!(body["movieTitle"], "The Matrix");
    assert!(body["message"].as_str().is_some_and(|m| !m.is_empty()));
    let left = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty());

    let events = db::events::list(&app.state.db).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "download.failed");
    assert_eq!(events[0].actor, "system");
    assert_eq!(events[0].payload["movieId"], json!(movie_id));
    assert_eq!(
        events[0].dedupe_key,
        Some(format!("download:{}", download.id))
    );
}

#[tokio::test]
async fn a_transport_error_does_not_store_the_target_url() {
    let app = App::new().await;
    // Port 1 is closed: the connection is refused.
    app.add_target("http://127.0.0.1:1/hook/secret-token").await;

    api::notifications::notify(
        &app.state,
        "grabbed",
        json!({ "movieId": 1, "movieTitle": "Heat" }),
    )
    .await;
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts, 1);
    let error = rows[0].last_error.as_deref().expect("the error is stored");
    assert!(error.contains("error sending request"), "{error}");
    assert!(!error.contains("secret-token"), "{error}");
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[tokio::test]
async fn a_failed_delivery_is_retried_then_abandoned() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(500))
        .expect(3)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;

    api::notifications::notify(
        &app.state,
        "grabbed",
        json!({ "movieId": 1, "movieTitle": "Heat" }),
    )
    .await;
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);
    assert_eq!(hook.received_requests().await.unwrap().len(), 1);
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts, 1);
    assert!(rows[0].last_error.as_deref().unwrap().contains("500"));

    // The retry waits: nothing is due yet.
    api::notifications::deliver_pending(&app.state).await;
    assert_eq!(hook.received_requests().await.unwrap().len(), 1);

    for _ in 0..2 {
        let row = notification_deliveries::Entity::find()
            .one(&app.state.db)
            .await
            .unwrap();
        if let Some(row) = row {
            let mut row: notification_deliveries::ActiveModel = row.into();
            row.next_attempt_at = Set(db::now());
            row.update(&app.state.db).await.unwrap();
        }
        api::notifications::deliver_pending(&app.state).await;
    }
    assert_eq!(hook.received_requests().await.unwrap().len(), 3);
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(rows.is_empty(), "the third failure abandons the delivery");
}

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::to_owned)
        .collect();
    keys.sort_unstable();
    keys
}

#[tokio::test]
async fn a_radarr_webhook_target_gets_grab_and_download_shapes() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&hook)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client).await;

    let mut app = App::new().await;
    app.add_named_target("Radarr", "radarr_webhook", &format!("{}/hook", hook.uri()))
        .await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let (movie_id, profiles) = app.seed_movie(library.path()).await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": client.uri(),
                "password": "good",
                "category": CATEGORY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    app.state
        .search_cache
        .insert("rel1".into(), cached_release(movie_id, profiles[0]));
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rel1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
    fs::write(&source, b"movie").unwrap();
    app.add_completed(movie_id, profiles[1], "good", &source.to_string_lossy())
        .await;
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));

    app.state.base_origin = Some("https://unseenarr.example.com".to_owned());
    app.state.base_path = "/unseenarr".to_owned();
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 2);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let mut bodies: Vec<Value> = requests
        .iter()
        .map(|request| request.body_json().unwrap())
        .collect();
    bodies.sort_by_key(|body| body["eventType"].as_str().unwrap().to_owned());
    assert_eq!(
        bodies
            .iter()
            .map(|body| body["eventType"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Download", "Grab"]
    );

    let grab = &bodies[1];
    assert_eq!(
        sorted_keys(grab),
        [
            "applicationUrl",
            "customFormatInfo",
            "downloadClient",
            "downloadClientType",
            "downloadId",
            "eventType",
            "instanceName",
            "movie",
            "release",
            "remoteMovie"
        ]
    );
    assert_eq!(
        sorted_keys(&grab["movie"]),
        [
            "filePath",
            "folderPath",
            "genres",
            "id",
            "images",
            "imdbId",
            "originalLanguage",
            "overview",
            "releaseDate",
            "tags",
            "title",
            "tmdbId",
            "year"
        ]
    );
    assert_eq!(
        sorted_keys(&grab["release"]),
        [
            "customFormatScore",
            "customFormats",
            "indexer",
            "indexerFlags",
            "languages",
            "quality",
            "qualityVersion",
            "releaseGroup",
            "releaseTitle",
            "size"
        ]
    );
    assert_eq!(
        sorted_keys(&grab["remoteMovie"]),
        ["imdbId", "title", "tmdbId", "year"]
    );
    assert_eq!(grab["movie"]["title"], "The Matrix");
    assert_eq!(
        grab["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert!(grab["release"]["quality"].is_string());

    let download = &bodies[0];
    assert_eq!(
        sorted_keys(download),
        [
            "applicationUrl",
            "customFormatInfo",
            "deletedFiles",
            "downloadClient",
            "downloadClientType",
            "downloadId",
            "eventType",
            "instanceName",
            "isUpgrade",
            "movie",
            "movieFile",
            "release",
            "remoteMovie"
        ]
    );
    assert_eq!(download["isUpgrade"], false);
    assert_eq!(
        download["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert!(download["deletedFiles"].is_null());
    assert_eq!(
        sorted_keys(&download["movieFile"]),
        [
            "dateAdded",
            "id",
            "indexerFlags",
            "languages",
            "mediaInfo",
            "path",
            "quality",
            "qualityVersion",
            "relativePath",
            "releaseGroup",
            "sceneName",
            "size",
            "sourcePath"
        ]
    );
    assert_eq!(
        sorted_keys(&download["release"]),
        ["indexer", "indexerFlags", "releaseTitle", "size"]
    );
    let left = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty(), "sent deliveries leave the queue");
}

#[tokio::test]
async fn the_test_endpoint_queues_arr_test_payloads() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&hook)
        .await;

    let mut app = App::new().await;
    let radarr = app
        .add_named_target("Radarr", "radarr_webhook", &format!("{}/hook", hook.uri()))
        .await;
    let sonarr = app
        .add_named_target("Sonarr", "sonarr_webhook", &format!("{}/hook", hook.uri()))
        .await;

    for target in [&radarr, &sonarr] {
        let id = target["id"].as_i64().unwrap();
        let (status, _) = app
            .owner(Method::POST, &format!("{TARGETS}/{id}/test"), None)
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = app
        .owner(Method::POST, &format!("{TARGETS}/999/test"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    app.state.base_origin = Some("https://unseenarr.example.com".to_owned());
    app.state.base_path = "/unseenarr".to_owned();
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 2);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let mut bodies: Vec<Value> = requests
        .iter()
        .map(|request| request.body_json().unwrap())
        .collect();
    bodies.sort_by_key(|body| {
        if body.get("remoteMovie").is_some() {
            "radarr"
        } else {
            "sonarr"
        }
        .to_owned()
    });
    assert_eq!(bodies[0]["eventType"], "Test");
    assert_eq!(
        bodies[0]["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert_eq!(
        sorted_keys(&bodies[0]),
        [
            "applicationUrl",
            "eventType",
            "instanceName",
            "movie",
            "release",
            "remoteMovie"
        ]
    );
    assert_eq!(bodies[1]["eventType"], "Test");
    assert_eq!(
        bodies[1]["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert_eq!(
        sorted_keys(&bodies[1]),
        [
            "applicationUrl",
            "episodes",
            "eventType",
            "instanceName",
            "series"
        ]
    );
    let left = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty(), "sent deliveries leave the queue");
}

#[tokio::test]
async fn arr_webhook_targets_reject_failed_at_create_and_update() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let url = format!("{}/hook", hook.uri());
    let app = App::new().await;

    // Create: `failed` is refused for both arr kinds, with the field named.
    for kind in ["radarr_webhook", "sonarr_webhook"] {
        let (status, reply) = app
            .owner(
                Method::POST,
                TARGETS,
                Some(json!({
                    "name": format!("Bad {kind}"),
                    "kind": kind,
                    "url": url,
                    "events": ["grabbed", "failed"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{kind} {reply}");
        assert_eq!(reply["code"], "validation");
        assert_eq!(reply["errors"][0]["field"], "events");
        assert!(
            reply["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("`failed`"),
            "{reply}"
        );
    }
    let (status, list) = app.owner(Method::GET, TARGETS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]), "a refused create stores nothing");

    // Update: a valid arr target cannot be patched onto `failed` either.
    let created = app.add_named_target("Radarr", "radarr_webhook", &url).await;
    assert_eq!(created["events"], json!(["grabbed", "imported"]));
    let id = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{TARGETS}/{id}"),
            Some(json!({ "events": ["failed"] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "events");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{TARGETS}/{id}"),
            Some(json!({ "name": "Renamed" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["events"], json!(["grabbed", "imported"]));

    // A legacy row stored before the rejection still never queues a
    // `failed` delivery, and an update that keeps `failed` is refused
    // until the events are fixed.
    let legacy = db::notifications::create(
        &app.state.db,
        db::notifications::Values {
            name: "Legacy".into(),
            kind: "radarr_webhook".into(),
            url: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new(&url)),
            events: vec!["failed".into()],
            enabled: true,
        },
    )
    .await
    .unwrap();
    api::notifications::notify(
        &app.state,
        "failed",
        json!({ "movieId": 1, "movieTitle": "Heat", "message": "disk full" }),
    )
    .await;
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(rows.is_empty(), "failed events never queue arr payloads");
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);

    let legacy_path = format!("{TARGETS}/{}", legacy.id);
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &legacy_path,
            Some(json!({ "name": "Still bad" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &legacy_path,
            Some(json!({ "events": ["grabbed"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["events"], json!(["grabbed"]));
}

#[tokio::test]
async fn delivery_settings_are_readable_and_editable() {
    let app = App::new().await;
    let path = "/api/v1/settings/notifications/delivery";

    let (status, defaults) = app.owner(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{defaults}");
    assert_eq!(
        defaults,
        json!({
            "deliveryIntervalSeconds": 15,
            "maxAttempts": 3,
            "retrySeconds": 60,
            "overridden": []
        })
    );

    let (status, updated) = app
        .owner(
            Method::PUT,
            path,
            Some(json!({
                "deliveryIntervalSeconds": 60,
                "maxAttempts": 5,
                "retrySeconds": 120
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["deliveryIntervalSeconds"], 60);
    assert_eq!(updated["maxAttempts"], 5);
    assert_eq!(updated["retrySeconds"], 120);

    let (status, partial) = app
        .owner(Method::PUT, path, Some(json!({ "maxAttempts": 7 })))
        .await;
    assert_eq!(status, StatusCode::OK, "{partial}");
    assert_eq!(partial["deliveryIntervalSeconds"], 60);
    assert_eq!(partial["maxAttempts"], 7);
    assert_eq!(partial["retrySeconds"], 120);

    let (status, stored) = app.owner(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored, partial);

    for (field, value) in [
        ("deliveryIntervalSeconds", 0),
        ("deliveryIntervalSeconds", 86_401),
        ("maxAttempts", 0),
        ("maxAttempts", 101),
        ("retrySeconds", 0),
        ("retrySeconds", 86_401),
    ] {
        let mut body = serde_json::Map::new();
        body.insert(field.to_owned(), json!(value));
        let (status, reply) = app
            .owner(Method::PUT, path, Some(Value::Object(body)))
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}={value} {reply}"
        );
        assert_eq!(reply["errors"][0]["field"], field);
    }
}

#[tokio::test]
async fn delivery_setting_environment_overrides_are_read_only() {
    let mut app = App::new().await;
    let key = api::notifications::RETRY_SECONDS_KEY;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        db::settings::Overrides::var_name(key),
        "120".to_owned(),
    )]);
    app.router = router(app.state.clone());
    let path = "/api/v1/settings/notifications/delivery";

    let (status, current) = app.owner(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["retrySeconds"], 120);
    assert_eq!(current["overridden"], json!(["retrySeconds"]));

    let (status, reply) = app
        .owner(Method::PUT, path, Some(json!({ "retrySeconds": 60 })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_NOTIFICATIONS_RETRY_SECONDS")
    );
}

#[tokio::test]
async fn delivery_timing_settings_are_honoured() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(500))
        .expect(2)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;

    // A long retry wait: after one failed send the delivery is not due
    // for half an hour, let alone at once.
    db::settings::set_i64(&app.state.db, api::notifications::RETRY_SECONDS_KEY, 3600)
        .await
        .unwrap();
    api::notifications::notify(
        &app.state,
        "grabbed",
        json!({ "movieId": 1, "movieTitle": "Heat" }),
    )
    .await;
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);
    assert_eq!(hook.received_requests().await.unwrap().len(), 1);
    let rows = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts, 1);
    assert!(
        db::notifications::due(&app.state.db, &db::notifications::later(1800), 10)
            .await
            .unwrap()
            .is_empty(),
        "the configured retry wait has not passed yet"
    );
    assert_eq!(
        db::notifications::due(&app.state.db, &db::notifications::later(7200), 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // With one attempt allowed, the next failure drops the delivery.
    db::settings::set_i64(&app.state.db, api::notifications::MAX_ATTEMPTS_KEY, 1)
        .await
        .unwrap();
    let mut row: notification_deliveries::ActiveModel = rows[0].clone().into();
    row.next_attempt_at = Set(db::now());
    row.update(&app.state.db).await.unwrap();
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);
    assert_eq!(hook.received_requests().await.unwrap().len(), 2);
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "the configured maximum drops the delivery"
    );
}

#[tokio::test]
async fn a_sonarr_webhook_target_gets_grab_and_download_payloads() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(3)
        .mount(&hook)
        .await;
    let client = MockServer::start().await;
    mount_qbittorrent(&client).await;

    let mut app = App::new().await;
    app.add_named_target("Sonarr", "sonarr_webhook", &format!("{}/hook", hook.uri()))
        .await;
    let library = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = app.seed_show(library.path()).await;
    let episode_id = episode_ids[0];
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": client.uri(),
                "password": "good",
                "category": CATEGORY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    // Grab: the Sonarr-shaped Grab payload reaches the target.
    app.state.search_cache.insert(
        "rel-tv".into(),
        cached_tv_release(
            show_id,
            episode_id,
            5,
            "Example.Show.S01E01.720p.WEBDL.x264-GRP",
        ),
    );
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": "rel-tv" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    app.state.base_origin = Some("https://unseenarr.example.com".to_owned());
    app.state.base_path = "/unseenarr".to_owned();
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let bodies = hook_bodies(&hook).await;
    assert_eq!(bodies.len(), 1);
    let grab = &bodies[0];
    assert_eq!(grab["eventType"], "Grab");
    assert_eq!(
        sorted_keys(grab),
        [
            "applicationUrl",
            "customFormatInfo",
            "downloadClient",
            "downloadClientType",
            "downloadId",
            "episodes",
            "eventType",
            "instanceName",
            "release",
            "series"
        ]
    );
    assert_eq!(
        grab["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert_eq!(grab["series"]["title"], "Example Show");
    assert_eq!(grab["episodes"][0]["id"], episode_id);
    assert_eq!(grab["episodes"][0]["episodeNumber"], 1);
    assert_eq!(
        grab["release"]["releaseTitle"],
        "Example.Show.S01E01.720p.WEBDL.x264-GRP"
    );
    assert_eq!(grab["downloadClientType"], "qBittorrent");

    // Import: the Sonarr-shaped Download payload reaches the target. The
    // assertions below read the templated file name, so renaming is on.
    db::settings::set_bool(&app.state.db, "naming.rename_episodes", true)
        .await
        .unwrap();
    let low = downloads
        .path()
        .join("Example.Show.S01E01.720p.WEBDL.x264-GRP.mkv");
    fs::write(&low, b"episode low").unwrap();
    app.add_completed_show(
        show_id,
        episode_id,
        "hash-low",
        "Example.Show.S01E01.720p.WEBDL.x264-GRP",
        5,
        &low,
    )
    .await;
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let bodies = hook_bodies(&hook).await;
    assert_eq!(bodies.len(), 2);
    let download = &bodies[1];
    assert_eq!(download["eventType"], "Download");
    assert_eq!(
        sorted_keys(download),
        [
            "applicationUrl",
            "customFormatInfo",
            "deletedFiles",
            "downloadClient",
            "downloadClientType",
            "downloadId",
            "episodeFile",
            "episodes",
            "eventType",
            "instanceName",
            "isUpgrade",
            "release",
            "series"
        ]
    );
    assert_eq!(download["isUpgrade"], false);
    assert_eq!(
        download["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert!(download["deletedFiles"].is_null());
    assert_eq!(download["series"]["title"], "Example Show");
    assert_eq!(download["episodes"].as_array().unwrap().len(), 1);
    assert_eq!(download["episodes"][0]["id"], episode_id);
    assert!(
        download["episodeFile"]["relativePath"]
            .as_str()
            .unwrap()
            .contains("WEBDL-720p"),
        "{download}"
    );
    assert_eq!(
        download["release"]["releaseTitle"],
        "Example.Show.S01E01.720p.WEBDL.x264-GRP"
    );
    assert_eq!(download["release"]["releaseType"], 1);

    // Replacement import: Download with isUpgrade and the replaced file.
    let high = downloads
        .path()
        .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
    fs::write(&high, b"episode high").unwrap();
    app.add_completed_show(
        show_id,
        episode_id,
        "hash-high",
        "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
        3,
        &high,
    )
    .await;
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let bodies = hook_bodies(&hook).await;
    assert_eq!(bodies.len(), 3);
    let upgrade = &bodies[2];
    assert_eq!(upgrade["eventType"], "Download");
    assert_eq!(
        upgrade["applicationUrl"],
        "https://unseenarr.example.com/unseenarr"
    );
    assert_eq!(upgrade["isUpgrade"], true);
    let deleted = upgrade["deletedFiles"].as_array().expect("deletedFiles");
    assert_eq!(deleted.len(), 1, "{upgrade}");
    assert!(
        deleted[0]["relativePath"]
            .as_str()
            .unwrap()
            .contains("WEBDL-720p"),
        "{upgrade}"
    );
    assert!(
        upgrade["episodeFile"]["relativePath"]
            .as_str()
            .unwrap()
            .contains("WEBDL-1080p"),
        "{upgrade}"
    );
    let left = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty(), "sent deliveries leave the queue");
}

#[test]
fn openapi_exposes_every_notification_event() {
    let document = serde_json::to_value(api::openapi()).unwrap();
    assert_eq!(
        document["components"]["schemas"]["NotificationEvent"]["enum"],
        json!(db::notifications::EVENTS)
    );
}
