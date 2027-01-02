//! Integration tests for the seeding page, filters and seeding alerts
//! (issue #739, docs/05-api.md).

use api::downloads::Poller;
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{
    libraries, notification_deliveries, quality_profiles, role_permissions, roles, root_folders,
    user_role_libraries, user_roles,
};
use db::movies::{Metadata, NewMovie};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::download::DownloadState;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const HASH: &str = "8c212779b4abde7c6bc608063a0d008b7e40ce32";
const TARGET_HASH: &str = "a805d0e7b651acc7a53443c25e96ca80e1c41e30";
const CATEGORY: &str = "unseenarr";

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
        self.member_scoped(email, permissions, None).await
    }

    async fn member_scoped(
        &self,
        email: &str,
        permissions: &[&str],
        library_id: Option<i32>,
    ) -> String {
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
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            all_libraries: Set(library_id.is_none()),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        if let Some(library_id) = library_id {
            user_role_libraries::ActiveModel {
                user_id: Set(user_id),
                role_id: Set(role.id),
                library_id: Set(library_id),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        cookie.unwrap()
    }

    async fn seed_movie_in_library(&self, title: &str, year: i32, library_id: i32) -> i32 {
        let folder = root_folders::ActiveModel {
            path: Set(format!("/{library_id}/{title}")),
            library_id: Set(library_id),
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
                    tmdb_id: year * 100 + title.len() as i32,
                    imdb_id: None,
                    title: title.to_owned(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_ascii_lowercase(),
                    year,
                    overview: None,
                    runtime: Some(120),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: format!("{title} ({year})"),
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

    async fn create_indexer(&self, name: &str) -> i32 {
        self.create_indexer_kind(name, "torznab").await
    }

    async fn create_indexer_kind(&self, name: &str, kind: &str) -> i32 {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                tv_categories: json!([]),
                name: name.into(),
                kind: kind.into(),
                url: "http://indexer.test/api".into(),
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

    async fn qb_client(&self, base_url: &str) -> i32 {
        self.qb_client_with_remove_completed(base_url, false).await
    }

    async fn qb_client_with_remove_completed(&self, base_url: &str, remove_completed: bool) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "qBit".into(),
                kind: "qbittorrent".into(),
                url: base_url.into(),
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

    async fn download(
        &self,
        movie_id: i32,
        client_id: i32,
        indexer_id: i32,
        obligation: &SeedObligation,
    ) -> i32 {
        db::downloads::create_with_client_item_added_flags_and_obligation(
            &self.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: Some(indexer_id),
                download_client_id: Some(client_id),
                client_download_id: HASH.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "imported".into(),
            },
            false,
            &[],
            Some(obligation),
        )
        .await
        .unwrap()
        .id
    }

    async fn source_download(&self, movie_id: i32, client_id: i32, indexer_id: i32) -> i32 {
        db::downloads::create(
            &self.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: Some(indexer_id),
                download_client_id: Some(client_id),
                client_download_id: HASH.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "imported".into(),
            },
        )
        .await
        .unwrap()
        .id
    }

    #[allow(clippy::too_many_arguments)]
    async fn cross_seed(
        &self,
        source_download_id: i32,
        client_id: i32,
        target_indexer_id: i32,
        target_hash: &str,
        target_title: &str,
        obligation: &SeedObligation,
        state: &str,
    ) -> i32 {
        db::cross_seeds::insert_checked(
            &self.state.db,
            db::cross_seeds::NewCrossSeed {
                download_client_id: Some(client_id),
                source_download_id: Some(source_download_id),
                source_indexer_id: None,
                target_indexer_id: Some(target_indexer_id),
                source_hash: HASH.into(),
                source_release_title: "The.Matrix.1999.1080p.BluRay".into(),
                target_indexer_name: "Target".into(),
                target_guid: format!("guid-{target_hash}"),
                target_release_title: target_title.into(),
                target_info_hash: Some(target_hash.into()),
                target_save_path: None,
                match_kind: Some("exact".into()),
                state: state.into(),
                reason: None,
                seed_obligation: Some(*obligation),
            },
        )
        .await
        .unwrap()
        .expect("the cross-seed row")
        .id
    }

    async fn add_target(&self, hook_url: &str) {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/settings/notifications",
                Some(json!({
                    "name": "Hooks",
                    "kind": "webhook",
                    "url": hook_url,
                    "events": ["seeding_stopped", "seeding_disappeared"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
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

fn torrent_entry(
    hash: &str,
    name: &str,
    state: &str,
    ratio: f64,
    seeding_time: i64,
    content_path: &str,
) -> Value {
    json!({
        "hash": hash,
        "name": name,
        "category": CATEGORY,
        "state": state,
        "progress": 1.0,
        "size": 10_000_000_000_i64,
        "amount_left": 0,
        "dlspeed": 0,
        "eta": 0,
        "ratio": ratio,
        "seeding_time": seeding_time,
        "ratio_limit": -1.0,
        "seeding_time_limit": -1,
        "save_path": "/downloads",
        "content_path": content_path,
    })
}

fn torrent(state: &str, ratio: f64, seeding_time: i64) -> Value {
    json!([torrent_entry(
        HASH,
        "The.Matrix.1999.1080p.BluRay",
        state,
        ratio,
        seeding_time,
        "/downloads/The.Matrix.1999.1080p.BluRay",
    )])
}

async fn mount_torrents(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_torrents_unreachable(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .mount(server)
        .await;
}

async fn mount_qb_delete(server: &MockServer, expect: u64) {
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(expect)
        .mount(server)
        .await;
}

async fn attach_movie_indexer_and_client(app: &App, server: &MockServer) -> (i32, i32, i32) {
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app.qb_client(&server.uri()).await;
    (movie_id, indexer_id, client_id)
}

#[tokio::test]
async fn seeding_values_match_the_client_and_filter_by_status() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 0.75, 1800)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().expect("a list of seeding items");
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["id"], id);
    assert_eq!(item["movieId"], movie_id);
    assert_eq!(item["movieTitle"], "The Matrix");
    assert_eq!(item["movieYear"], 1999);
    assert_eq!(item["releaseTitle"], "The.Matrix.1999.1080p.BluRay");
    assert_eq!(item["indexerId"], indexer_id);
    assert_eq!(item["indexerName"], "Alpha");
    assert_eq!(item["downloadClientName"], "qBit");
    assert_eq!(item["torrentHash"], HASH);
    assert_eq!(item["status"], "open");
    assert_eq!(item["reason"], Value::Null);
    assert_eq!(item["torrentState"], "uploading");
    assert_eq!(item["ratio"], 0.75);
    assert_eq!(item["seedingTimeSeconds"], 1800);
    assert_eq!(item["minimumRatio"], 1.5);
    assert_eq!(item["minimumSeedTimeSeconds"], 7200);
    assert_eq!(item["rule"], "both");
    assert_eq!(item["remainingRatio"], 0.75);
    assert_eq!(item["remainingSeedTimeSeconds"], 5400);

    let (status, body) = app
        .owner(Method::GET, "/api/v1/seeding?status=open", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);

    for filter in ["met", "atRisk", "unknown"] {
        let (status, body) = app
            .owner(
                Method::GET,
                &format!("/api/v1/seeding?status={filter}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{filter}");
        assert!(body.as_array().unwrap().is_empty(), "{filter}: {body}");
    }

    let (status, body) = app
        .owner(Method::GET, "/api/v1/seeding?status=later", None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 1.6, 7200)).await;
    let (status, body) = app
        .owner(Method::GET, "/api/v1/seeding?status=met", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "met");
    assert_eq!(items[0]["ratio"], 1.6);
    assert_eq!(items[0]["seedingTimeSeconds"], 7200);
    assert_eq!(items[0]["remainingRatio"], 0.0);
    assert_eq!(items[0]["remainingSeedTimeSeconds"], 0);
}

#[tokio::test]
async fn paused_torrent_with_an_open_obligation_shows_as_at_risk() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("pausedUP", 0.5, 600)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let (status, body) = app
        .owner(Method::GET, "/api/v1/seeding?status=atRisk", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "atRisk");
    assert_eq!(items[0]["reason"], "paused");
    assert_eq!(items[0]["torrentState"], "pausedUP");
    assert_eq!(items[0]["remainingRatio"], 1.0);
    assert_eq!(items[0]["remainingSeedTimeSeconds"], 6600);

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("stoppedUP", 0.5, 600)).await;
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["status"], "atRisk");
    assert_eq!(body[0]["reason"], "stopped");
}

#[tokio::test]
async fn user_without_queue_read_cannot_list_seeding() {
    let app = App::new().await;
    let denied = app.member("reader@example.com", &["library:read"]).await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/seeding", Some(&denied), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let allowed = app.member("queue@example.com", &["queue:read"]).await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/seeding", Some(&allowed), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn unreachable_client_shows_unknown_and_sends_no_notification() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents_unreachable(&server).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "unknown");
    assert_eq!(items[0]["reason"], "unreachable");
    assert_eq!(items[0]["ratio"], Value::Null);
    assert_eq!(items[0]["seedingTimeSeconds"], Value::Null);
    assert_eq!(items[0]["torrentState"], Value::Null);

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let deliveries = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(
        deliveries.is_empty(),
        "an unreachable client sends no alert"
    );
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.seeding_alert, None);
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 0);
    hook.verify().await;
}

#[tokio::test]
async fn stopped_torrent_notifies_once_until_it_seeds_again() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("pausedUP", 0.5, 600)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let deliveries = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1, "one delivery for the stop event");
    assert_eq!(deliveries[0].event, "seeding_stopped");
    assert_eq!(deliveries[0].payload["event"], "seeding_stopped");
    assert_eq!(deliveries[0].payload["movieId"], movie_id);
    assert_eq!(
        deliveries[0].payload["releaseTitle"],
        "The.Matrix.1999.1080p.BluRay"
    );
    assert_eq!(deliveries[0].payload["reason"], "paused");
    assert_eq!(deliveries[0].payload["torrentState"], "pausedUP");
    assert_eq!(deliveries[0].payload["minimumRatio"], 1.5);
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.seeding_alert.as_deref(), Some("seeding_stopped"));

    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    poller.poll(&app.state, 3000, 2).await.unwrap();
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a second poll repeats no notification"
    );

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 0.5, 600)).await;
    poller.poll(&app.state, 4000, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.seeding_alert, None, "seeding again clears the alert");

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("pausedUP", 0.5, 600)).await;
    poller.poll(&app.state, 5000, 2).await.unwrap();
    let deliveries = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1, "stopping again is a new event");
    assert_eq!(deliveries[0].event, "seeding_stopped");
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].body_json::<Value>().unwrap()["event"],
        "seeding_stopped"
    );
}

#[tokio::test]
async fn seen_then_disappeared_torrent_notifies_once_and_shows_as_at_risk() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 0.5, 600)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.seeding_seen, "the first sweep saw the torrent");
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["status"], "atRisk");
    assert_eq!(body[0]["reason"], "missing");
    assert_eq!(body[0]["torrentState"], Value::Null);

    poller.poll(&app.state, 2000, 2).await.unwrap();
    poller.poll(&app.state, 3000, 2).await.unwrap();
    let deliveries = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].event, "seeding_disappeared");
    assert_eq!(deliveries[0].payload["reason"], "missing");
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.seeding_alert.as_deref(), Some("seeding_disappeared"));
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
    hook.verify().await;
}

#[tokio::test]
async fn never_seen_missing_torrent_sends_no_notification() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert!(!row.seeding_seen);
    assert_eq!(row.seeding_alert, None);
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    hook.verify().await;
}

#[tokio::test]
async fn met_then_removed_by_the_sweep_sends_no_alert_and_leaves_the_page() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent("stoppedUP", 1.5, 7200);
    finished[0]["ratio_limit"] = json!(1.0);
    mount_torrents(&server, finished).await;
    mount_qb_delete(&server, 1).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.seeding_met, "the met fact is stored before deletion");
    assert_eq!(row.seeding_alert, None);
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]), "the met torrent leaves the page");
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    hook.verify().await;
}

#[tokio::test]
async fn met_then_removed_by_hand_sends_no_alert_and_leaves_the_page() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 1.5, 7200)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.seeding_met);
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["status"], "met", "still in the client shows as met");

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    poller.poll(&app.state, 2000, 2).await.unwrap();
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    hook.verify().await;
}

#[tokio::test]
async fn new_stricter_obligation_on_the_same_hash_is_open_again() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 1.5, 7200)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let older = SeedObligation::new(Some(1.0), Some(3600), SeedRule::Both).expect("obligation");
    let old_id = app.download(movie_id, client_id, indexer_id, &older).await;
    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    let old_row = db::downloads::find(&app.state.db, old_id)
        .await
        .unwrap()
        .unwrap();
    assert!(old_row.seeding_met);

    let stricter = SeedObligation::new(Some(2.0), Some(7200), SeedRule::Both).expect("obligation");
    let new_id = db::downloads::create_with_client_item_added_flags_and_obligation(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: Some(indexer_id),
            download_client_id: Some(client_id),
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&stricter),
    )
    .await
    .unwrap()
    .id;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "open");
    assert_eq!(items[0]["minimumRatio"], 2.0);
    assert_eq!(items[0]["id"], new_id);

    poller.poll(&app.state, 2000, 2).await.unwrap();
    let new_row = db::downloads::find(&app.state.db, new_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!new_row.seeding_met);

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    poller.poll(&app.state, 3000, 2).await.unwrap();
    let deliveries = notification_deliveries::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].event, "seeding_disappeared");
    assert_eq!(api::notifications::deliver_pending(&app.state).await, 1);
}

#[tokio::test]
async fn failed_met_write_keeps_the_torrent_out_of_the_removal_sweep() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent("stoppedUP", 1.5, 7200);
    finished[0]["ratio_limit"] = json!(1.0);
    mount_torrents(&server, finished).await;
    mount_qb_delete(&server, 0).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;
    app.state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_seeding_met BEFORE UPDATE OF seeding_met ON downloads \
             WHEN NEW.seeding_met = 1 BEGIN SELECT RAISE(ABORT, 'met write failed'); END",
        )
        .await
        .unwrap();

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
    let row = db::downloads::find(&app.state.db, id)
        .await
        .unwrap()
        .unwrap();
    assert!(!row.seeding_met);
    assert_eq!(row.seeding_alert, None);
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn queue_removal_of_a_shared_item_does_not_alert_the_seeding_page() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 0.5, 600)).await;
    mount_qb_delete(&server, 1).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let imported_id = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;
    let active_id = db::downloads::create_with_client_item_added(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: "downloading".into(),
        },
        true,
    )
    .await
    .unwrap()
    .id;
    let (status, body) = app
        .owner(Method::DELETE, &format!("/api/v1/queue/{active_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let imported = db::downloads::find(&app.state.db, imported_id)
        .await
        .unwrap()
        .unwrap();
    assert!(imported.seeding_met);
    assert_eq!(imported.seeding_alert, None);

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
    hook.verify().await;
}

#[tokio::test]
async fn seeding_page_shows_a_cross_seeded_torrent_with_its_own_details() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let movie_id = app.seed_movie().await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let client_id = app.qb_client(&server.uri()).await;
    let source_id = app
        .source_download(movie_id, client_id, source_indexer)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.cross_seed(
        source_id,
        client_id,
        target_indexer,
        TARGET_HASH,
        "The.Matrix.1999.2160p.BluRay.x265-TARGET",
        &obligation,
        "seeding",
    )
    .await;
    mount_torrents(
        &server,
        json!([torrent_entry(
            TARGET_HASH,
            "The.Matrix.1999.2160p.BluRay.x265-TARGET",
            "uploading",
            0.5,
            1800,
            "/downloads/The.Matrix.1999.1080p.BluRay",
        )]),
    )
    .await;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().expect("a list of seeding items");
    assert_eq!(items.len(), 1, "{body}");
    let item = &items[0];
    assert_eq!(item["torrentHash"], json!(TARGET_HASH));
    assert_eq!(
        item["releaseTitle"],
        json!("The.Matrix.1999.2160p.BluRay.x265-TARGET")
    );
    assert_eq!(item["movieId"], json!(movie_id));
    assert_eq!(item["indexerId"], json!(target_indexer));
    assert_eq!(item["indexerName"], json!("Target"));
    assert_eq!(item["status"], json!("open"));
    assert_eq!(item["minimumRatio"], json!(1.5));
    assert_eq!(item["remainingRatio"], json!(1.0));
    assert_eq!(item["seedingTimeSeconds"], json!(1800));
}

#[tokio::test]
async fn a_cross_seed_still_adding_does_not_show_or_alert() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let movie_id = app.seed_movie().await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let client_id = app.qb_client(&server.uri()).await;
    let source_id = app
        .source_download(movie_id, client_id, source_indexer)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.cross_seed(
        source_id,
        client_id,
        target_indexer,
        TARGET_HASH,
        "The.Matrix.1999.2160p.BluRay.x265-TARGET",
        &obligation,
        "adding",
    )
    .await;
    // The target torrent is still stopped while its recheck runs.
    mount_torrents(
        &server,
        json!([torrent_entry(
            TARGET_HASH,
            "The.Matrix.1999.2160p.BluRay.x265-TARGET",
            "pausedUP",
            0.0,
            0,
            "/downloads/The.Matrix.1999.1080p.BluRay",
        )]),
    )
    .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a torrent still being added raises no false alert"
    );
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
    hook.verify().await;
}

#[tokio::test]
async fn sweep_keeps_a_cross_seed_target_and_raises_no_alert_for_the_source() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let movie_id = app.seed_movie().await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let source_obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let source_id = app
        .download(movie_id, client_id, source_indexer, &source_obligation)
        .await;
    let target_obligation =
        SeedObligation::new(Some(2.0), Some(7200), SeedRule::Both).expect("obligation");
    app.cross_seed(
        source_id,
        client_id,
        target_indexer,
        TARGET_HASH,
        "The.Matrix.1999.2160p.BluRay.x265-TARGET",
        &target_obligation,
        "seeding",
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(HASH))
        .and(body_string_contains("deleteFiles=false"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut source_torrent = torrent_entry(
        HASH,
        "The.Matrix.1999.1080p.BluRay",
        "stoppedUP",
        1.5,
        7200,
        "/downloads/Shared",
    );
    source_torrent["ratio_limit"] = json!(1.0);
    mount_torrents(
        &server,
        json!([
            source_torrent,
            torrent_entry(
                TARGET_HASH,
                "The.Matrix.1999.2160p.BluRay.x265-TARGET",
                "uploading",
                0.5,
                1800,
                "/downloads/Shared",
            ),
        ]),
    )
    .await;

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "removing the met source raises no alert"
    );

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(
        &server,
        json!([torrent_entry(
            TARGET_HASH,
            "The.Matrix.1999.2160p.BluRay.x265-TARGET",
            "uploading",
            0.5,
            1800,
            "/downloads/Shared",
        )]),
    )
    .await;
    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().expect("a list of seeding items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["torrentHash"], json!(TARGET_HASH));
    assert_eq!(
        items[0]["releaseTitle"],
        json!("The.Matrix.1999.2160p.BluRay.x265-TARGET")
    );
    assert_eq!(items[0]["indexerName"], json!("Target"));
    assert_eq!(items[0]["status"], json!("open"));
    hook.verify().await;
}

#[tokio::test]
async fn seeding_sweep_skips_deletion_when_the_seeding_listing_fails() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent("stoppedUP", 1.5, 7200);
    finished[0]["ratio_limit"] = json!(1.0);
    mount_torrents(&server, finished).await;
    mount_qb_delete(&server, 0).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;
    app.state
        .db
        .execute_unprepared("DROP TABLE cross_seeds")
        .await
        .unwrap();

    Poller::new().poll(&app.state, 1000, 2).await.unwrap();
    server.verify().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_completed_marks_rows_loaded_under_the_lock_as_met() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent_entry(
        HASH,
        "The.Matrix.1999.1080p.BluRay",
        "stoppedUP",
        1.5,
        7200,
        "/downloads/Shared",
    );
    finished["ratio_limit"] = json!(1.0);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([finished]))
                .set_delay(std::time::Duration::from_millis(400)),
        )
        .mount(&server)
        .await;
    mount_qb_delete(&server, 1).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;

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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let second = db::downloads::create_with_client_item_added_flags_and_obligation(
            &app.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: Some(indexer_id),
                download_client_id: Some(client_id),
                client_download_id: HASH.into(),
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
    let second_row = db::downloads::find(&app.state.db, second)
        .await
        .unwrap()
        .unwrap();
    assert!(
        second_row.seeding_met,
        "the under-lock row is marked met before delete"
    );
    server.verify().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_completed_skips_deletion_when_the_under_lock_met_write_fails() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent_entry(
        HASH,
        "The.Matrix.1999.1080p.BluRay",
        "stoppedUP",
        1.5,
        7200,
        "/downloads/Shared",
    );
    finished["ratio_limit"] = json!(1.0);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([finished]))
                .set_delay(std::time::Duration::from_millis(400)),
        )
        .mount(&server)
        .await;
    mount_qb_delete(&server, 0).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;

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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let second = db::downloads::create_with_client_item_added_flags_and_obligation(
            &app.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: Some(indexer_id),
                download_client_id: Some(client_id),
                client_download_id: HASH.into(),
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
        app.state
            .db
            .execute_unprepared(&format!(
                "CREATE TRIGGER fail_second_met BEFORE UPDATE OF seeding_met ON downloads \
                 WHEN NEW.id = {second} AND NEW.seeding_met = 1 \
                 BEGIN SELECT RAISE(ABORT, 'met write failed'); END"
            ))
            .await
            .unwrap();
        second
    };
    let (polled, second) = tokio::join!(poller.poll(&app.state, 1000, 2), finish_import);
    polled.unwrap();
    let second_row = db::downloads::find(&app.state.db, second)
        .await
        .unwrap()
        .unwrap();
    assert!(!second_row.seeding_met);
    server.verify().await;
}

#[tokio::test]
async fn seeding_alert_updates_every_row_of_a_shared_group() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("pausedUP", 0.5, 600)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let first = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;
    let second = app
        .download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let mut poller = Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();
    for id in [first, second] {
        let row = db::downloads::find(&app.state.db, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.seeding_alert.as_deref(), Some("seeding_stopped"));
    }

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 0.5, 600)).await;
    poller.poll(&app.state, 2000, 2).await.unwrap();
    for id in [first, second] {
        let row = db::downloads::find(&app.state.db, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.seeding_alert, None);
    }
}

#[tokio::test]
async fn met_either_obligation_reports_no_amount_left() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, torrent("uploading", 1.5, 600)).await;
    let (movie_id, indexer_id, client_id) = attach_movie_indexer_and_client(&app, &server).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Either).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "met");
    assert_eq!(items[0]["remainingRatio"], 0.0);
    assert_eq!(items[0]["remainingSeedTimeSeconds"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn met_row_imported_under_the_lock_does_not_alert_on_the_next_poll() {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&hook)
        .await;
    let app = App::new().await;
    app.add_target(&format!("{}/hook", hook.uri())).await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let mut finished = torrent_entry(
        HASH,
        "The.Matrix.1999.1080p.BluRay",
        "stoppedUP",
        1.5,
        7200,
        "/downloads/Shared",
    );
    finished["ratio_limit"] = json!(1.0);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([finished]))
                .set_delay(std::time::Duration::from_millis(400)),
        )
        .mount(&server)
        .await;
    mount_qb_delete(&server, 1).await;
    let movie_id = app.seed_movie().await;
    let indexer_id = app.create_indexer("Alpha").await;
    let client_id = app
        .qb_client_with_remove_completed(&server.uri(), true)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    app.download(movie_id, client_id, indexer_id, &obligation)
        .await;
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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let second = db::downloads::create_with_client_item_added_flags_and_obligation(
            &app.state.db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: Some(indexer_id),
                download_client_id: Some(client_id),
                client_download_id: HASH.into(),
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
    assert!(
        db::downloads::find(&app.state.db, second)
            .await
            .unwrap()
            .unwrap()
            .seeding_met
    );

    server.reset().await;
    mount_qb_login(&server).await;
    mount_torrents(&server, json!([])).await;
    poller.poll(&app.state, 2000, 2).await.unwrap();
    assert!(
        notification_deliveries::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "a met row imported under the lock never alerts as disappeared"
    );
    hook.verify().await;
}

#[tokio::test]
async fn cross_seed_settings_require_settings_manage_and_save_fields() {
    let app = App::new().await;
    let first = app.create_indexer("Alpha").await;
    let second = app.create_indexer("Beta").await;

    let reader = app.member("reader@example.com", &["settings:read"]).await;
    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/settings/cross-seed",
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let manage = app
        .member("manager@example.com", &["settings:manage"])
        .await;
    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/settings/cross-seed",
            Some(&manage),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["indexerIds"], json!([]));
    assert_eq!(body["categories"], json!([]));
    assert_eq!(body["tag"], "cross-seed");
    assert_eq!(body["scanIntervalHours"], 6);
    let indexers = body["indexers"].as_array().unwrap();
    assert_eq!(indexers.len(), 2, "{body}");
    assert!(
        indexers
            .iter()
            .all(|indexer| indexer["kind"] == "torznab" && indexer["selected"] == false)
    );

    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/cross-seed",
            Some(&manage),
            Some(json!({
                "enabled": false,
                "indexerIds": [first],
                "categories": [5000, 2000, 5000],
                "tag": " seeded ",
                "scanIntervalHours": 12,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["indexerIds"], json!([first]));
    assert_eq!(body["categories"], json!([5000, 2000]));
    assert_eq!(body["tag"], "seeded");
    assert_eq!(body["scanIntervalHours"], 12);
    let stored_first = db::indexers::find(&app.state.db, first)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert!(stored_first.enable_cross_seed);
    assert!(stored_first.cross_seed_enabled_at.is_some());
    let stored_second = db::indexers::find(&app.state.db, second)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert!(!stored_second.enable_cross_seed);
    assert!(stored_second.cross_seed_enabled_at.is_none());

    for (patch, field) in [
        (json!({ "categories": [-1] }), "categories"),
        (json!({ "tag": "" }), "tag"),
        (json!({ "tag": "one,two" }), "tag"),
        (json!({ "scanIntervalHours": 0 }), "scanIntervalHours"),
        (json!({ "indexerIds": [9999] }), "indexerIds"),
    ] {
        let (status, _, body) = app
            .send(
                Method::PUT,
                "/api/v1/settings/cross-seed",
                Some(&manage),
                Some(patch),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["errors"][0]["field"], field, "{body}");
    }

    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/cross-seed",
            Some(&reader),
            Some(json!({ "enabled": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn cross_seed_results_show_reasons_and_sources_and_scan_needs_system_tasks() {
    let app = App::new().await;
    let movie_id = app.seed_movie().await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let client_id = app.qb_client(&server.uri()).await;
    let source_id = app
        .source_download(movie_id, client_id, source_indexer)
        .await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let reason = "the torrent is already in the client";
    db::cross_seeds::insert_checked(
        &app.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(source_id),
            source_indexer_id: Some(source_indexer),
            target_indexer_id: Some(target_indexer),
            source_hash: HASH.into(),
            source_release_title: "The.Matrix.1999.1080p.BluRay".into(),
            target_indexer_name: "Target".into(),
            target_guid: "target-guid-rejected".into(),
            target_release_title: "The.Matrix.1999.1080p.BluRay.x264-TARGET".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: None,
            match_kind: Some("exact".into()),
            state: "rejected".into(),
            reason: Some(reason.into()),
            seed_obligation: Some(obligation),
        },
    )
    .await
    .unwrap()
    .expect("the rejected row");

    let (status, body) = app.owner(Method::GET, "/api/v1/cross-seeds", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    let item = &items[0];
    assert_eq!(item["sourceDownloadId"], source_id);
    assert_eq!(item["sourceReleaseTitle"], "The.Matrix.1999.1080p.BluRay");
    assert_eq!(item["sourceHash"], HASH);
    assert_eq!(item["sourceIndexerName"], "Source");
    assert_eq!(item["movieId"], movie_id);
    assert_eq!(item["movieTitle"], "The Matrix");
    assert_eq!(item["downloadClientName"], "qBit");
    assert_eq!(item["targetIndexerId"], target_indexer);
    assert_eq!(item["targetIndexerName"], "Target");
    assert_eq!(item["state"], "rejected");
    assert_eq!(item["reason"], reason);
    assert_eq!(item["matchKind"], "exact");

    let (status, body) = app
        .owner(Method::GET, "/api/v1/cross-seeds?state=rejected", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    let (status, body) = app
        .owner(Method::GET, "/api/v1/cross-seeds?state=adding", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
    let (status, body) = app
        .owner(Method::GET, "/api/v1/cross-seeds?state=bogus", None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let (status, body) = app
        .owner(Method::GET, "/api/v1/cross-seeds/sources", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sources = body.as_array().unwrap();
    assert_eq!(sources.len(), 1, "{body}");
    assert_eq!(sources[0]["downloadId"], source_id);
    assert_eq!(sources[0]["releaseTitle"], "The.Matrix.1999.1080p.BluRay");
    assert_eq!(sources[0]["sourceHash"], HASH);
    assert_eq!(sources[0]["matchCount"], 1);
    assert_eq!(sources[0]["rejectedCount"], 1);
    assert_eq!(sources[0]["scannedAt"], Value::Null);

    let reader = app.member("queue@example.com", &["queue:read"]).await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/cross-seeds", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let denied = app.member("library@example.com", &["library:read"]).await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/cross-seeds", Some(&denied), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/cross-seeds/sources",
            Some(&denied),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/cross-seeds/scan",
            Some(&reader),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let tasks = app.member("tasks@example.com", &["system:tasks"]).await;
    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/cross-seeds/scan",
            Some(&tasks),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scanned"], 0);
    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/cross-seeds/scan",
            Some(&tasks),
            Some(json!({ "downloadId": source_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scanned"], 0);
    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/cross-seeds/scan",
            Some(&tasks),
            Some(json!({ "downloadId": 99999 })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn related_torrents_share_source_details_on_seeding_and_queue() {
    let app = App::new().await;
    let server = MockServer::start().await;
    mount_qb_login(&server).await;
    let movie_id = app.seed_movie().await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let client_id = app.qb_client(&server.uri()).await;
    let source_obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    let source_id = app
        .download(movie_id, client_id, source_indexer, &source_obligation)
        .await;
    let target_obligation =
        SeedObligation::new(Some(2.0), Some(3600), SeedRule::Both).expect("obligation");
    app.cross_seed(
        source_id,
        client_id,
        target_indexer,
        TARGET_HASH,
        "The.Matrix.1999.2160p.BluRay.x265-TARGET",
        &target_obligation,
        "seeding",
    )
    .await;
    mount_torrents(
        &server,
        json!([
            torrent_entry(
                HASH,
                "The.Matrix.1999.1080p.BluRay",
                "uploading",
                0.5,
                1800,
                "/downloads/The.Matrix.1999.1080p.BluRay",
            ),
            torrent_entry(
                TARGET_HASH,
                "The.Matrix.1999.2160p.BluRay.x265-TARGET",
                "uploading",
                0.5,
                1800,
                "/downloads/The.Matrix.1999.1080p.BluRay",
            ),
        ]),
    )
    .await;

    let (status, body) = app.owner(Method::GET, "/api/v1/seeding", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 2, "{body}");
    let source = items
        .iter()
        .find(|item| item["torrentHash"] == HASH)
        .expect("the source item");
    assert_eq!(source["crossSeed"], false);
    assert_eq!(source["sourceDownloadId"], source_id);
    assert_eq!(source["sourceHash"], HASH);
    let target = items
        .iter()
        .find(|item| item["torrentHash"] == TARGET_HASH)
        .expect("the cross-seed item");
    assert_eq!(target["crossSeed"], true);
    assert_eq!(target["sourceDownloadId"], source_id);
    assert_eq!(target["sourceHash"], HASH);

    let active_hash = "3333333333333333333333333333333333333333";
    let active = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: Some(source_indexer),
            download_client_id: Some(client_id),
            client_download_id: active_hash.into(),
            release_title: "The.Matrix.1999.2160p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    db::cross_seeds::insert_checked(
        &app.state.db,
        db::cross_seeds::NewCrossSeed {
            download_client_id: Some(client_id),
            source_download_id: Some(active.id),
            source_indexer_id: Some(source_indexer),
            target_indexer_id: Some(target_indexer),
            source_hash: active_hash.into(),
            source_release_title: "The.Matrix.1999.2160p.BluRay".into(),
            target_indexer_name: "Target".into(),
            target_guid: "active-target-guid".into(),
            target_release_title: "The.Matrix.1999.2160p.BluRay.x265-TARGET".into(),
            target_info_hash: Some(TARGET_HASH.into()),
            target_save_path: None,
            match_kind: Some("exact".into()),
            state: "seeding".into(),
            reason: None,
            seed_obligation: None,
        },
    )
    .await
    .unwrap()
    .expect("the active related row");

    let (status, body) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let queue = body.as_array().unwrap();
    let active_item = queue
        .iter()
        .find(|item| item["id"] == active.id)
        .expect("the active download");
    let related = active_item["relatedCrossSeeds"].as_array().unwrap();
    assert_eq!(related.len(), 1, "{body}");
    assert_eq!(
        related[0]["releaseTitle"],
        "The.Matrix.1999.2160p.BluRay.x265-TARGET"
    );
    assert_eq!(related[0]["indexerName"], "Target");
    assert_eq!(related[0]["state"], "seeding");
}

#[tokio::test]
async fn cross_seed_settings_validation_edges_and_environment_overrides() {
    let mut app = App::new().await;
    let torznab = app.create_indexer("Torznab").await;
    let newznab = app.create_indexer_kind("Newznab", "newznab").await;
    let manage = app
        .member("manager@example.com", &["settings:manage"])
        .await;

    let too_many: Vec<i32> = (0..101).collect();
    for (patch, field) in [
        (json!({ "indexerIds": [newznab] }), "indexerIds"),
        (json!({ "categories": [1_000_001] }), "categories"),
        (json!({ "categories": too_many }), "categories"),
        (json!({ "tag": "a".repeat(65) }), "tag"),
        (json!({ "scanIntervalHours": 8761 }), "scanIntervalHours"),
    ] {
        let (status, _, body) = app
            .send(
                Method::PUT,
                "/api/v1/settings/cross-seed",
                Some(&manage),
                Some(patch),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["errors"][0]["field"], field, "{body}");
    }

    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_CROSS_SEED_ENABLED".to_owned(),
        "OFF".to_owned(),
    )]);
    app.router = router(app.state.clone());
    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/settings/cross-seed",
            Some(&manage),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["overridden"], json!(["enabled"]));
    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/cross-seed",
            Some(&manage),
            Some(json!({ "enabled": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_CROSS_SEED_ENABLED"),
        "{body}"
    );
    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/cross-seed",
            Some(&manage),
            Some(json!({ "indexerIds": [torznab], "tag": "other" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["indexerIds"], json!([torznab]));
    assert_eq!(body["tag"], "other");
}

#[tokio::test]
async fn cross_seed_results_and_sources_are_scoped_and_filter_by_download() {
    let app = App::new().await;
    let kids = libraries::ActiveModel {
        name: Set("Kids".into()),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let client_id = app.qb_client("http://qb.test").await;
    let source_indexer = app.create_indexer("Source").await;
    let target_indexer = app.create_indexer("Target").await;
    let default_movie = app.seed_movie().await;
    let kids_movie = app.seed_movie_in_library("Kids Movie", 2024, kids.id).await;
    let default_source = app
        .source_download(default_movie, client_id, source_indexer)
        .await;
    let kids_hash = "AAAABBBBCCCCDDDDEEEEFFFF0000111122223333";
    let kids_source = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id: kids_movie,
            movie_profile_id: None,
            indexer_id: Some(source_indexer),
            download_client_id: Some(client_id),
            client_download_id: kids_hash.into(),
            release_title: "Kids.Movie.2024.1080p".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1_000,
            state: "imported".into(),
        },
    )
    .await
    .unwrap()
    .id;
    let obligation =
        SeedObligation::new(Some(1.5), Some(7200), SeedRule::Both).expect("obligation");
    for (source, hash, title, guid, state) in [
        (
            default_source,
            HASH,
            "The.Matrix.1999.1080p.BluRay.x264-TARGET",
            "default-guid",
            "seeding",
        ),
        (
            kids_source,
            kids_hash,
            "Kids.Movie.2024.1080p.x264-TARGET",
            "kids-guid",
            "rejected",
        ),
    ] {
        db::cross_seeds::insert_checked(
            &app.state.db,
            db::cross_seeds::NewCrossSeed {
                download_client_id: Some(client_id),
                source_download_id: Some(source),
                source_indexer_id: Some(source_indexer),
                target_indexer_id: Some(target_indexer),
                source_hash: hash.into(),
                source_release_title: title.into(),
                target_indexer_name: "Target".into(),
                target_guid: guid.into(),
                target_release_title: title.into(),
                target_info_hash: Some(TARGET_HASH.into()),
                target_save_path: None,
                match_kind: Some("exact".into()),
                state: state.into(),
                reason: None,
                seed_obligation: Some(obligation),
            },
        )
        .await
        .unwrap();
    }

    let (status, body) = app.owner(Method::GET, "/api/v1/cross-seeds", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 2, "{body}");

    let scoped = app
        .member_scoped("kid@example.com", &["queue:read"], Some(kids.id))
        .await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/cross-seeds", Some(&scoped), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["sourceDownloadId"], kids_source);
    assert_eq!(items[0]["movieTitle"], "Kids Movie");
    assert_eq!(items[0]["sourceHash"], kids_hash.to_ascii_lowercase());

    let (status, _, body) = app
        .send(
            Method::GET,
            &format!("/api/v1/cross-seeds?downloadId={kids_source}"),
            Some(&scoped),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    let (status, _, body) = app
        .send(
            Method::GET,
            &format!("/api/v1/cross-seeds?downloadId={default_source}"),
            Some(&scoped),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
    let (status, body) = app
        .owner(
            Method::GET,
            &format!("/api/v1/cross-seeds?downloadId={default_source}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["sourceDownloadId"], default_source);

    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/cross-seeds/sources",
            Some(&scoped),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sources = body.as_array().unwrap();
    assert_eq!(sources.len(), 1, "{body}");
    assert_eq!(sources[0]["downloadId"], kids_source);
    assert_eq!(sources[0]["movieTitle"], "Kids Movie");
}
