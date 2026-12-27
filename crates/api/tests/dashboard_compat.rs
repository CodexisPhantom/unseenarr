//! Dashboard compatibility reads on both mounts (issue #114, docs/14
//! section D): Homarr/Homepage `health`, `diskspace`, `calendar`,
//! `wanted/missing`, `history`, the queue reads and the ICS calendar
//! feeds, each with its declared permission.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{
    episode_file_episodes, episode_files, episodes, movie_files, quality_profiles,
    role_permissions, roles, seasons, shows, user_role_libraries, user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::permission::Permission;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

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
                Some(json!({
                    "name": "Owner",
                    "email": "owner@example.com",
                    "password": PASSWORD,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        app.owner = cookie.expect("owner session cookie");
        app
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let (status, _, cookie, value) = self.raw(method, path, cookie, key, body).await;
        (status, cookie, value)
    }

    async fn raw(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, String, Option<String>, Value) {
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
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|c| c.contains("session_token="))
            .map(|c| c.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, content_type, cookie, value)
    }

    async fn with_key(&self, method: Method, path: &str, key: &str) -> (StatusCode, Value) {
        let (status, _, _, value) = self.raw(method, path, None, Some(key), None).await;
        (status, value)
    }

    async fn get_text(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
    ) -> (StatusCode, String, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(key) = key {
            request = request.header("X-Api-Key", key);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            content_type,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let (status, _, _, reply) = self
            .raw(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(cookie),
                None,
                Some(json!({ "name": "Dashboard", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    /// An API key owned by a member whose `permissions` are scoped to the
    /// one library: the key inherits that scope, as a dashboard key
    /// handed to a restricted account would.
    async fn scoped_key(&self, email: &str, permissions: &[&str], library_id: i32) -> String {
        self.state.policy.admit_next_signup(email);
        let (status, _, cookie, body) = self
            .raw(
                Method::POST,
                "/api/auth/sign-up/email",
                None,
                None,
                Some(json!({
                    "email": email,
                    "password": PASSWORD,
                    "name": "Scoped",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let user_id = body["user"]["id"].as_str().unwrap().to_owned();
        let cookie = cookie.expect("signup session cookie");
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
            all_libraries: Set(false),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        user_role_libraries::ActiveModel {
            user_id: Set(user_id),
            role_id: Set(role.id),
            library_id: Set(library_id),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        self.create_key(&cookie, permissions).await
    }
}

/// `YYYY-MM-DD` of today plus `offset` days.
fn day(offset: i32) -> String {
    let today = chrono::Utc::now().date_naive();
    (today + chrono::Days::new(offset.max(0) as u64) - chrono::Days::new((-offset).max(0) as u64))
        .format("%Y-%m-%d")
        .to_string()
}

/// A midday UTC instant `offset` days from today.
fn instant(offset: i32) -> String {
    format!("{}T12:00:00Z", day(offset))
}

async fn seed_folder(app: &App, path: &str) -> i32 {
    db::root_folders::create(&app.state.db, path.to_owned())
        .await
        .unwrap()
        .id
}

async fn seed_show_folder(app: &App, path: &str) -> i32 {
    db::root_folders::create_for_kind(&app.state.db, path.to_owned(), db::profiles::SHOW)
        .await
        .unwrap()
        .id
}

struct MovieSeed {
    title: &'static str,
    tmdb_id: i32,
    monitored: bool,
    status: &'static str,
    in_cinemas: Option<String>,
    digital: Option<String>,
    physical: Option<String>,
}

async fn seed_movie(app: &App, folder_id: i32, seed: MovieSeed) -> i32 {
    let profile = quality_profiles::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    db::movies::create(
        &app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: seed.tmdb_id,
                imdb_id: None,
                title: seed.title.into(),
                original_title: None,
                original_language: None,
                sort_title: seed.title.to_lowercase(),
                year: 2026,
                overview: Some("An overview.".into()),
                runtime: Some(100),
                status: seed.status.into(),
                in_cinemas: seed.in_cinemas,
                digital_release: seed.digital,
                physical_release: seed.physical,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder_id,
            folder_name: seed.title.into(),
            monitored: seed.monitored,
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

async fn give_movie_file(app: &App, movie_id: i32) {
    let movie = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let link = movie
        .profiles
        .iter()
        .find(|profile| profile.is_primary)
        .unwrap();
    let file = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set("movie.mkv".into()),
        size: Set(1_000_000),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, link.id, Some(file.id))
        .await
        .unwrap();
}

async fn seed_download(
    app: &App,
    movie_id: i32,
    client_download_id: &str,
    state: &str,
    size: i64,
) -> i32 {
    db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: client_download_id.into(),
            release_title: "A.Release.2026-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size,
            state: state.into(),
        },
    )
    .await
    .unwrap()
    .id
}

async fn add_show(app: &App, folder_id: i32, tvdb_id: i32, title: &str, monitored: bool) -> i32 {
    shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        sort_title: Set(title.to_lowercase()),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set(title.into()),
        monitored: Set(monitored),
        root_folder_id: Set(folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

async fn add_episode(
    app: &App,
    show_id: i32,
    season: i32,
    number: i32,
    title: &str,
    air_utc: &str,
    monitored: bool,
) -> i32 {
    episodes::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(season),
        episode_number: Set(number),
        title: Set(title.into()),
        overview: Set(Some("Episode overview.".into())),
        air_date_utc: Set(Some(air_utc.into())),
        runtime: Set(Some(45)),
        monitored: Set(monitored),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

async fn give_episode_file(app: &App, show_id: i32, episode_id: i32) {
    let file = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set("Season 01/episode.mkv".into()),
        size: Set(500_000),
        quality_id: Set(3),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(file.id),
        episode_id: Set(episode_id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

fn ids(records: &[Value]) -> Vec<i32> {
    records
        .iter()
        .map(|record| i32::try_from(record["id"].as_i64().unwrap()).unwrap())
        .collect()
}

#[test]
fn feed_routes_declare_library_read() {
    assert_eq!(api::radarr_feed_routes().verify(), Ok(()));
    let routes = api::radarr_feed_routes();
    let entries = routes.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "/radarr/feed/v3/calendar/radarr.ics");
    assert_eq!(entries[0].permission, Some(Permission::LibraryRead));
    assert_eq!(api::sonarr_feed_routes().verify(), Ok(()));
    let routes = api::sonarr_feed_routes();
    let entries = routes.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "/sonarr/feed/v3/calendar/sonarr.ics");
    assert_eq!(entries[0].permission, Some(Permission::LibraryRead));
}

#[tokio::test]
async fn radarr_health_and_diskspace_reflect_root_folders() {
    let app = App::new().await;
    let media = TempDir::new().unwrap();
    let real = seed_folder(&app, &media.path().to_string_lossy()).await;
    let key = app
        .create_key(&app.owner, &["settings:read", "library:read"])
        .await;

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/health", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/diskspace", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    let disk = &body.as_array().unwrap()[0];
    assert_eq!(disk["id"], real);
    assert!(disk["freeSpace"].as_i64().unwrap() > 0, "{disk}");
    assert!(disk["totalSpace"].as_i64().unwrap() > 0, "{disk}");
    assert_eq!(
        disk["path"].as_str().unwrap(),
        media.path().to_string_lossy()
    );

    let gone = seed_folder(&app, "/definitely/not/a/folder").await;
    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/health", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    let check = &body.as_array().unwrap()[0];
    assert_eq!(check["type"], "warning");
    assert_eq!(check["source"], "RootFolder");
    assert!(
        check["message"]
            .as_str()
            .unwrap()
            .contains("/definitely/not/a/folder"),
        "{check}"
    );

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/diskspace", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gone_disk = body
        .as_array()
        .unwrap()
        .iter()
        .find(|disk| disk["id"] == gone)
        .expect("inaccessible folder is still listed");
    assert_eq!(gone_disk["freeSpace"], 0);
    assert_eq!(gone_disk["totalSpace"], 0);

    let library_only = app.create_key(&app.owner, &["library:read"]).await;
    for path in ["/radarr/api/v3/health", "/radarr/api/v3/diskspace"] {
        let (status, body) = app.with_key(Method::GET, path, &library_only).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["requiredPermission"], "settings:read", "{path}");
    }
}

#[tokio::test]
async fn radarr_calendar_and_wanted_missing_read_the_library() {
    let app = App::new().await;
    let folder = seed_folder(&app, "/movies").await;
    let soon = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Soon Movie",
            tmdb_id: 101,
            monitored: true,
            status: "announced",
            in_cinemas: None,
            digital: Some(day(1)),
            physical: None,
        },
    )
    .await;
    let later = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Later Movie",
            tmdb_id: 102,
            monitored: true,
            status: "announced",
            in_cinemas: None,
            digital: Some(day(30)),
            physical: None,
        },
    )
    .await;
    let unmonitored = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Unmonitored Movie",
            tmdb_id: 103,
            monitored: false,
            status: "announced",
            in_cinemas: None,
            digital: Some(day(1)),
            physical: None,
        },
    )
    .await;
    let owned = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Owned Movie",
            tmdb_id: 104,
            monitored: true,
            status: "released",
            in_cinemas: None,
            digital: None,
            physical: Some(day(1)),
        },
    )
    .await;
    give_movie_file(&app, owned).await;
    let dateless = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Dateless Movie",
            tmdb_id: 105,
            monitored: true,
            status: "tba",
            in_cinemas: None,
            digital: None,
            physical: None,
        },
    )
    .await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let window = format!(
        "/radarr/api/v3/calendar?start={}&end={}T23:59:59Z",
        day(0),
        day(2)
    );
    let (status, body) = app.with_key(Method::GET, &window, &key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut got = ids(body.as_array().unwrap());
    got.sort_unstable();
    let mut want = vec![soon, owned];
    want.sort_unstable();
    assert_eq!(got, want, "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/calendar", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(ids(body.as_array().unwrap()).contains(&(soon)), "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/calendar?start=2000-01-01&end=2100-01-01&unmonitored=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let all = ids(body.as_array().unwrap());
    assert!(all.contains(&(unmonitored)), "{body}");
    assert!(!all.contains(&(dateless)), "{body}");
    assert!(all.contains(&(later)), "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/wanted/missing", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    let mut got = ids(body["records"].as_array().unwrap());
    got.sort_unstable();
    let mut want = vec![soon, later, dateless];
    want.sort_unstable();
    assert_eq!(got, want, "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/wanted/missing?monitored=false",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["id"], unmonitored, "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/wanted/missing?sortKey=title&sortDirection=ascending&page=2&pageSize=2",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    assert_eq!(body["records"][0]["title"], "Soon Movie", "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/wanted/missing?pageSize=0",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["propertyName"], "pageSize", "{body}");

    let queue_only = app.create_key(&app.owner, &["settings:read"]).await;
    for path in ["/radarr/api/v3/calendar", "/radarr/api/v3/wanted/missing"] {
        let (status, body) = app.with_key(Method::GET, path, &queue_only).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["requiredPermission"], "library:read", "{path}");
    }
}

#[tokio::test]
async fn radarr_history_maps_native_events_and_enriches_downloads() {
    let app = App::new().await;
    let folder = seed_folder(&app, "/movies").await;
    let movie = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "History Movie",
            tmdb_id: 201,
            monitored: true,
            status: "released",
            in_cinemas: None,
            digital: Some(day(-1)),
            physical: None,
        },
    )
    .await;
    let download = seed_download(&app, movie, "hash123", "imported", 1_000).await;
    db::history::record_grabbed(
        &app.state.db,
        movie,
        json!({ "downloadId": download, "qualityId": 7, "releaseTitle": "History.Movie-GRP" })
            .to_string(),
    )
    .await
    .unwrap();
    db::history::record_imported(
        &app.state.db,
        movie,
        json!({ "clientDownloadId": "hash123", "qualityId": 7, "releaseTitle": "History.Movie-GRP", "relativePath": "m.mkv" })
            .to_string(),
    )
    .await
    .unwrap();
    db::history::record_failed(
        &app.state.db,
        movie,
        json!({ "releaseTitle": "History.Movie-GRP", "message": "stalled" }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_blocklisted(
        &app.state.db,
        movie,
        json!({ "releaseTitle": "History.Movie-GRP", "message": "stalled" }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_file_deleted(
        &app.state.db,
        movie,
        json!({ "fileId": 12, "relativePath": "m.mkv", "qualityId": 7 }).to_string(),
    )
    .await
    .unwrap();
    let key = app.create_key(&app.owner, &["queue:read"]).await;

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 5, "{body}");
    let records = body["records"].as_array().unwrap();
    let kinds: Vec<&str> = records
        .iter()
        .map(|record| record["eventType"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "movieFileDeleted",
            "unknown",
            "downloadFailed",
            "downloadFolderImported",
            "grabbed"
        ],
        "{body}"
    );
    assert_eq!(records[0]["data"]["relativePath"], "m.mkv", "{body}");
    assert_eq!(records[0]["quality"]["quality"]["id"], 7, "{body}");
    let grabbed = records.last().unwrap();
    assert_eq!(grabbed["downloadId"], "hash123", "{grabbed}");
    assert_eq!(grabbed["sourceTitle"], "History.Movie-GRP", "{grabbed}");
    assert_eq!(grabbed["quality"]["quality"]["id"], 7, "{grabbed}");
    assert!(grabbed["movie"].is_null(), "{grabbed}");
    assert_eq!(grabbed["data"]["qualityId"], "7", "{grabbed}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?includeMovie=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let grabbed = body["records"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(grabbed["movie"]["id"], movie, "{grabbed}");
    assert_eq!(grabbed["movie"]["title"], "History Movie", "{grabbed}");

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history?eventType=1", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history?eventType=4", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(
        body["records"][0]["eventType"], "movieFileDeleted",
        "{body}"
    );

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?downloadId=hash123",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?sortDirection=ascending",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"][0]["eventType"], "grabbed", "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history?eventType=99", &key)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["propertyName"], "eventType", "{body}");

    let library_only = app.create_key(&app.owner, &["library:read"]).await;
    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history", &library_only)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:read", "{body}");
}

#[tokio::test]
async fn homepage_radarr_widget_numbers_come_from_unseenarr() {
    let app = App::new().await;
    let folder = seed_folder(&app, "/movies").await;
    let owned = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Owned Movie",
            tmdb_id: 301,
            monitored: true,
            status: "released",
            in_cinemas: None,
            digital: Some(day(-5)),
            physical: None,
        },
    )
    .await;
    give_movie_file(&app, owned).await;
    seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Wanted Movie",
            tmdb_id: 302,
            monitored: true,
            status: "released",
            in_cinemas: None,
            digital: Some(day(-1)),
            physical: None,
        },
    )
    .await;
    let downloading = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Downloading Movie",
            tmdb_id: 303,
            monitored: true,
            status: "announced",
            in_cinemas: None,
            digital: Some(day(10)),
            physical: None,
        },
    )
    .await;
    seed_download(&app, downloading, "hash-homepage", "downloading", 2_000).await;
    let key = app
        .create_key(&app.owner, &["library:read", "queue:read"])
        .await;

    // Homepage's widget.js mapping for `movie`, verbatim in spirit:
    // wanted = monitored && !hasFile && isAvailable,
    // missing = monitored && !hasFile, have = hasFile.
    let (status, movies) = app
        .with_key(Method::GET, "/radarr/api/v3/movie", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{movies}");
    let movies = movies.as_array().unwrap();
    let wanted = movies
        .iter()
        .filter(|m| {
            m["monitored"].as_bool().unwrap()
                && !m["hasFile"].as_bool().unwrap()
                && m["isAvailable"].as_bool().unwrap()
        })
        .count();
    let missing = movies
        .iter()
        .filter(|m| m["monitored"].as_bool().unwrap() && !m["hasFile"].as_bool().unwrap())
        .count();
    let have = movies
        .iter()
        .filter(|m| m["hasFile"].as_bool().unwrap())
        .count();
    assert_eq!((wanted, missing, have), (1, 2, 1));

    // `queue/status` validates `totalCount`; `queue/details` is the
    // unpaged array Homepage maps downloads from.
    let (status, queue_status) = app
        .with_key(Method::GET, "/radarr/api/v3/queue/status", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{queue_status}");
    assert_eq!(queue_status["totalCount"], 1, "{queue_status}");
    assert_eq!(queue_status["count"], 1, "{queue_status}");
    assert_eq!(queue_status["unknownCount"], 0, "{queue_status}");
    assert_eq!(queue_status["errors"], false, "{queue_status}");

    let (status, details) = app
        .with_key(Method::GET, "/radarr/api/v3/queue/details", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{details}");
    let detail_records = details.as_array().unwrap();
    assert_eq!(detail_records.len(), 1, "{details}");
    assert_eq!(detail_records[0]["movieId"], downloading, "{details}");
    assert_eq!(detail_records[0]["status"], "downloading", "{details}");
    assert!(detail_records[0].get("sizeleft").is_some(), "{details}");
    assert!(detail_records[0].get("timeleft").is_some(), "{details}");

    // A show download reads as an unknown-movie queue record upstream.
    let tv_folder = seed_show_folder(&app, "/tv").await;
    let show = add_show(&app, tv_folder, 901, "Queue Show", true).await;
    seasons::ActiveModel {
        show_id: Set(show),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episode = add_episode(&app, show, 1, 1, "Pilot", &instant(1), true).await;
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id: show,
            episode_ids: vec![episode],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "tvhash".into(),
            release_title: "Queue.Show.S01E01-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 1_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let (status, queue_status) = app
        .with_key(Method::GET, "/radarr/api/v3/queue/status", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{queue_status}");
    assert_eq!(queue_status["totalCount"], 2, "{queue_status}");
    assert_eq!(queue_status["count"], 1, "{queue_status}");
    assert_eq!(queue_status["unknownCount"], 1, "{queue_status}");
}

#[tokio::test]
async fn radarr_ics_feed_serves_release_events() {
    let app = App::new().await;
    let folder = seed_folder(&app, "/movies").await;
    let movie = seed_movie(
        &app,
        folder,
        MovieSeed {
            title: "Feed Movie",
            tmdb_id: 401,
            monitored: true,
            status: "announced",
            in_cinemas: Some(day(40)),
            digital: Some(day(1)),
            physical: Some(day(2)),
        },
    )
    .await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let (status, content_type, text) = app
        .get_text(
            Method::GET,
            "/radarr/feed/v3/calendar/radarr.ics",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(content_type.contains("text/calendar"), "{content_type}");
    assert!(text.contains("BEGIN:VCALENDAR"), "{text}");
    assert!(
        text.contains("X-WR-CALNAME:Radarr Movies Calendar"),
        "{text}"
    );
    assert!(
        text.contains(&format!("UID:Unseenarr_movie_{movie}_digital")),
        "{text}"
    );
    assert!(
        text.contains("SUMMARY:Feed Movie (Digital Release)"),
        "{text}"
    );
    assert!(
        text.contains("SUMMARY:Feed Movie (Physical Release)"),
        "{text}"
    );
    assert!(text.contains("STATUS:TENTATIVE"), "{text}");
    assert!(
        text.contains(&format!("DTSTART;VALUE=DATE:{}", day(1).replace('-', ""))),
        "{text}"
    );
    // The cinema date is outside the default future window.
    assert!(!text.contains("(Theatrical Release)"), "{text}");

    let (status, _, text) = app
        .get_text(
            Method::GET,
            "/radarr/feed/v3/calendar/radarr.ics?releaseTypes=digitalRelease",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("(Digital Release)"), "{text}");
    assert!(!text.contains("(Physical Release)"), "{text}");

    let (status, _, text) = app
        .get_text(
            Method::GET,
            "/radarr/feed/v3/calendar/radarr.ics?pastDays=0&futureDays=0",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(!text.contains("BEGIN:VEVENT"), "{text}");

    // Calendar apps pass the key as a query parameter.
    let (status, _, text) = app
        .get_text(
            Method::GET,
            &format!("/radarr/feed/v3/calendar/radarr.ics?apikey={key}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("BEGIN:VEVENT"), "{text}");

    let (status, _, _) = app
        .get_text(Method::GET, "/radarr/feed/v3/calendar/radarr.ics", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let settings_only = app.create_key(&app.owner, &["settings:read"]).await;
    let (status, _, text) = app
        .get_text(
            Method::GET,
            "/radarr/feed/v3/calendar/radarr.ics",
            Some(&settings_only),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
}

#[tokio::test]
async fn sonarr_dashboard_health_diskspace_calendar_and_wanted() {
    let app = App::new().await;
    let media = TempDir::new().unwrap();
    let folder = seed_show_folder(&app, &media.path().to_string_lossy()).await;
    let show = add_show(&app, folder, 9501, "Dashboard Show", true).await;
    seasons::ActiveModel {
        show_id: Set(show),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let ep1 = add_episode(&app, show, 1, 1, "First", &instant(1), true).await;
    let ep2 = add_episode(&app, show, 1, 2, "Second", &instant(1), true).await;
    give_episode_file(&app, show, ep2).await;
    let ep3 = add_episode(&app, show, 1, 3, "Third", &instant(30), true).await;
    let ep4 = add_episode(&app, show, 1, 4, "Fourth", &instant(1), false).await;
    let other = add_show(&app, folder, 9502, "Other Show", false).await;
    seasons::ActiveModel {
        show_id: Set(other),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let ep5 = add_episode(&app, other, 1, 1, "Other First", &instant(1), true).await;

    let key = app
        .create_key(&app.owner, &["settings:read", "library:read"])
        .await;

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/health", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/diskspace", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let disk = body
        .as_array()
        .unwrap()
        .iter()
        .find(|disk| disk["id"] == folder)
        .expect("the tv folder disk");
    assert!(disk["freeSpace"].as_i64().unwrap() > 0, "{disk}");
    assert!(disk["totalSpace"].as_i64().unwrap() > 0, "{disk}");

    seed_show_folder(&app, "/definitely/not/a/tv/folder").await;
    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/health", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["type"], "warning", "{body}");
    assert_eq!(body[0]["source"], "RootFolder", "{body}");

    let window = format!(
        "/sonarr/api/v3/calendar?start={}T00:00:00Z&end={}T23:59:59Z&includeSeries=true&includeEpisodeFile=true",
        day(0),
        day(2)
    );
    let (status, body) = app.with_key(Method::GET, &window, &key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let episodes = body.as_array().unwrap();
    let mut got = ids(episodes);
    got.sort_unstable();
    let mut want = vec![ep1, ep2, ep5];
    want.sort_unstable();
    assert_eq!(got, want, "{body}");
    let first = episodes
        .iter()
        .find(|episode| episode["id"] == ep1)
        .unwrap();
    assert_eq!(first["series"]["title"], "Dashboard Show", "{first}");
    assert!(first["episodeFile"].is_null(), "{first}");
    let second = episodes
        .iter()
        .find(|episode| episode["id"] == ep2)
        .unwrap();
    assert!(!second["episodeFile"].is_null(), "{second}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/calendar?start=2000-01-01&end=2100-01-01&unmonitored=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(ids(body.as_array().unwrap()).contains(&(ep4)), "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/wanted/missing", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");
    let mut got = ids(body["records"].as_array().unwrap());
    got.sort_unstable();
    let mut want = vec![ep1, ep3];
    want.sort_unstable();
    assert_eq!(got, want, "{body}");

    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/wanted/missing?monitored=false&includeSeries=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");
    let mut got = ids(body["records"].as_array().unwrap());
    got.sort_unstable();
    let mut want = vec![ep4, ep5];
    want.sort_unstable();
    assert_eq!(got, want, "{body}");
    assert!(
        body["records"].as_array().unwrap()[0]["series"].is_object(),
        "{body}"
    );
}

#[tokio::test]
async fn sonarr_queue_and_history_read_downloads() {
    let app = App::new().await;
    let folder = seed_show_folder(&app, "/tv").await;
    let show = add_show(&app, folder, 9601, "Queue Show", true).await;
    seasons::ActiveModel {
        show_id: Set(show),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let ep1 = add_episode(&app, show, 1, 1, "Pilot", &instant(1), true).await;
    let download = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id: show,
            episode_ids: vec![ep1],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "tvhash1".into(),
            release_title: "Queue.Show.S01E01-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 3_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let key = app
        .create_key(&app.owner, &["queue:read", "library:read"])
        .await;

    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/queue?includeSeries=true&includeEpisode=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    let record = &body["records"][0];
    assert_eq!(record["seriesId"], show, "{record}");
    assert_eq!(record["episodeId"], ep1, "{record}");
    assert_eq!(record["seasonNumber"], 1, "{record}");
    assert_eq!(record["episode"]["title"], "Pilot", "{record}");
    assert_eq!(record["series"]["title"], "Queue Show", "{record}");
    assert_eq!(record["status"], "downloading", "{record}");
    assert_eq!(record["downloadId"], "tvhash1", "{record}");

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/queue", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let record = &body["records"][0];
    assert_eq!(record["seriesId"], show, "{record}");
    assert!(record["series"].is_null(), "{record}");
    assert!(record["episode"].is_null(), "{record}");

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/queue/status", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalCount"], 1, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    assert_eq!(body["unknownCount"], 0, "{body}");
    assert_eq!(body["errors"], false, "{body}");

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/queue/details", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["seriesId"], show, "{body}");
    assert_eq!(body[0]["episodeId"], ep1, "{body}");

    db::history::record_grabbed_show(
        &app.state.db,
        None,
        None,
        json!({ "downloadId": download.id, "qualityId": 3, "releaseTitle": "Queue.Show.S01E01-GRP" })
            .to_string(),
    )
    .await
    .unwrap();
    db::history::record_imported_show(
        &app.state.db,
        None,
        None,
        json!({ "episodeIds": [ep1], "qualityId": 3, "releaseTitle": "Queue.Show.S01E01-GRP" })
            .to_string(),
    )
    .await
    .unwrap();

    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/history?includeSeries=true&includeEpisode=true",
            &key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(records[0]["eventType"], "downloadFolderImported", "{body}");
    let grabbed = records.last().unwrap();
    assert_eq!(grabbed["eventType"], "grabbed", "{grabbed}");
    assert_eq!(grabbed["episodeId"], ep1, "{grabbed}");
    assert_eq!(grabbed["seriesId"], show, "{grabbed}");
    assert_eq!(grabbed["downloadId"], "tvhash1", "{grabbed}");
    assert_eq!(grabbed["episode"]["id"], ep1, "{grabbed}");
    assert_eq!(grabbed["series"]["id"], show, "{grabbed}");

    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/history?eventType=1", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["eventType"], "grabbed", "{body}");

    let library_only = app.create_key(&app.owner, &["library:read"]).await;
    for path in [
        "/sonarr/api/v3/history",
        "/sonarr/api/v3/queue",
        "/sonarr/api/v3/queue/status",
        "/sonarr/api/v3/queue/details",
    ] {
        let (status, body) = app.with_key(Method::GET, path, &library_only).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["requiredPermission"], "queue:read", "{path}");
    }
}

#[tokio::test]
async fn sonarr_history_excludes_deleted_movies_and_keeps_deleted_shows() {
    let app = App::new().await;
    let movie_folder = seed_folder(&app, "/movies").await;
    let movie = seed_movie(
        &app,
        movie_folder,
        MovieSeed {
            title: "Deleted Movie",
            tmdb_id: 9582,
            monitored: true,
            status: "released",
            in_cinemas: None,
            digital: None,
            physical: None,
        },
    )
    .await;
    let movie_row = db::history::record_imported(
        &app.state.db,
        movie,
        json!({ "movieTitle": "Deleted Movie", "releaseTitle": "Deleted.Movie" }).to_string(),
    )
    .await
    .unwrap();
    let show_folder = seed_show_folder(&app, "/tv").await;
    let show = add_show(&app, show_folder, 9582, "Deleted Show", true).await;
    let show_row = db::history::record_grabbed_show(
        &app.state.db,
        Some(show),
        None,
        json!({ "showId": show, "releaseTitle": "Deleted.Show.S01" }).to_string(),
    )
    .await
    .unwrap();
    let bare_show_row =
        db::history::record_failed_show(&app.state.db, Some(show), None, "{}".into())
            .await
            .unwrap();

    db::movies::delete(&app.state.db, movie).await.unwrap();
    db::shows::delete(&app.state.db, show).await.unwrap();

    let key = app.create_key(&app.owner, &["queue:read"]).await;
    let (status, body) = app
        .with_key(Method::GET, "/sonarr/api/v3/history", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(ids(records), vec![bare_show_row.id, show_row.id], "{body}");
    assert!(
        records.iter().all(|record| record["id"] != movie_row.id),
        "{body}"
    );
    let named_show = records
        .iter()
        .find(|record| record["id"] == show_row.id)
        .unwrap();
    assert_eq!(named_show["seriesId"], show, "{body}");
    let bare_show = records
        .iter()
        .find(|record| record["id"] == bare_show_row.id)
        .unwrap();
    assert_eq!(bare_show["seriesId"], 0, "{body}");
    assert_eq!(bare_show["episodeId"], 0, "{body}");

    // The Radarr listing keeps its movie_id rule, so deleting a movie still
    // removes its rows from that history.
    let (status, body) = app
        .with_key(Method::GET, "/radarr/api/v3/history", &key)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 0, "{body}");
}

#[tokio::test]
async fn sonarr_ics_feed_serves_episode_events() {
    let app = App::new().await;
    let folder = seed_show_folder(&app, "/tv").await;
    let show = add_show(&app, folder, 9701, "Feed Show", true).await;
    seasons::ActiveModel {
        show_id: Set(show),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let ep1 = add_episode(&app, show, 1, 1, "Premiere", &instant(1), true).await;
    let ep2 = add_episode(&app, show, 1, 2, "Second", &instant(2), true).await;
    give_episode_file(&app, show, ep2).await;
    seasons::ActiveModel {
        show_id: Set(show),
        season_number: Set(2),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_episode(&app, show, 2, 1, "Returns", &instant(3), true).await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let (status, content_type, text) = app
        .get_text(
            Method::GET,
            "/sonarr/feed/v3/calendar/sonarr.ics",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(content_type.contains("text/calendar"), "{content_type}");
    assert!(text.contains("X-WR-CALNAME:Sonarr TV Schedule"), "{text}");
    assert!(
        text.contains(&format!("UID:Unseenarr_episode_{ep1}")),
        "{text}"
    );
    assert!(
        text.contains("SUMMARY:Feed Show - 1x01 - Premiere"),
        "{text}"
    );
    assert!(text.contains("SUMMARY:Feed Show - 1x02 - Second"), "{text}");
    assert!(text.contains("STATUS:TENTATIVE"), "{text}");
    assert!(text.contains("STATUS:CONFIRMED"), "{text}");
    assert!(text.contains("DTSTART:"), "{text}");

    let (status, _, text) = app
        .get_text(
            Method::GET,
            "/sonarr/feed/v3/calendar/sonarr.ics?premieresOnly=true&asAllDay=true",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        text.contains("SUMMARY:Feed Show - 1x01 - Premiere"),
        "{text}"
    );
    assert!(
        text.contains("SUMMARY:Feed Show - 2x01 - Returns"),
        "{text}"
    );
    assert!(!text.contains("1x02"), "{text}");
    assert!(text.contains("DTSTART;VALUE=DATE:"), "{text}");

    let (status, _, _) = app
        .get_text(Method::GET, "/sonarr/feed/v3/calendar/sonarr.ics", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dashboard_page_size_is_capped_at_500() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["queue:read", "library:read"])
        .await;

    // 500 is accepted on every paged dashboard read.
    for path in [
        "/radarr/api/v3/history?pageSize=500",
        "/sonarr/api/v3/history?pageSize=500",
        "/radarr/api/v3/wanted/missing?pageSize=500",
        "/sonarr/api/v3/wanted/missing?pageSize=500",
        "/radarr/api/v3/queue?pageSize=500",
        "/sonarr/api/v3/queue?pageSize=500",
    ] {
        let (status, body) = app.with_key(Method::GET, path, &key).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }

    // Anything larger is a 400 validation error naming pageSize, the
    // same bound as the native history and audit listings.
    for path in [
        "/radarr/api/v3/history?pageSize=501",
        "/sonarr/api/v3/history?pageSize=501",
        "/radarr/api/v3/wanted/missing?pageSize=501",
        "/sonarr/api/v3/wanted/missing?pageSize=501",
        "/radarr/api/v3/queue?pageSize=501",
        "/sonarr/api/v3/queue?pageSize=501",
        "/radarr/api/v3/history?pageSize=2147483647",
    ] {
        let (status, body) = app.with_key(Method::GET, path, &key).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body[0]["propertyName"], "pageSize", "{path}: {body}");
        assert_eq!(
            body[0]["errorMessage"], "must be 1 to 500",
            "{path}: {body}"
        );
    }
}

#[tokio::test]
async fn scoped_history_paging_totals_and_filters_do_not_leak_other_libraries() {
    let app = App::new().await;
    let kids = db::libraries::create(&app.state.db, "Kids".into())
        .await
        .unwrap()
        .library;
    let kids_folder =
        db::root_folders::create_in_library(&app.state.db, "/kids-movies".into(), kids.id)
            .await
            .unwrap()
            .id;
    let adult_folder = seed_folder(&app, "/movies").await;
    let movie_seed = |title: &'static str, tmdb_id: i32| MovieSeed {
        title,
        tmdb_id,
        monitored: true,
        status: "released",
        in_cinemas: None,
        digital: Some(day(-1)),
        physical: None,
    };
    let kids1 = seed_movie(&app, kids_folder, movie_seed("Kids One", 201)).await;
    let kids2 = seed_movie(&app, kids_folder, movie_seed("Kids Two", 202)).await;
    let kids3 = seed_movie(&app, kids_folder, movie_seed("Kids Three", 203)).await;
    let adult1 = seed_movie(&app, adult_folder, movie_seed("Adult One", 204)).await;
    let adult2 = seed_movie(&app, adult_folder, movie_seed("Adult Two", 205)).await;
    let kids_download = seed_download(&app, kids1, "kids-hash", "imported", 1_000).await;
    let adult_download = seed_download(&app, adult1, "adult-hash", "imported", 1_000).await;
    let k_grabbed = db::history::record_grabbed(
        &app.state.db,
        kids1,
        json!({ "downloadId": kids_download }).to_string(),
    )
    .await
    .unwrap();
    let k_imported = db::history::record_imported(
        &app.state.db,
        kids2,
        json!({ "clientDownloadId": "kids-hash" }).to_string(),
    )
    .await
    .unwrap();
    let k_failed = db::history::record_failed(&app.state.db, kids3, "{}".into())
        .await
        .unwrap();
    db::history::record_grabbed(
        &app.state.db,
        adult1,
        json!({ "downloadId": adult_download }).to_string(),
    )
    .await
    .unwrap();
    // Same client id string as the kids rows, but in the other library.
    db::history::record_imported(
        &app.state.db,
        adult2,
        json!({ "clientDownloadId": "kids-hash" }).to_string(),
    )
    .await
    .unwrap();

    let scoped = app
        .scoped_key("kid@example.com", &["queue:read"], kids.id)
        .await;
    let owner_key = app.create_key(&app.owner, &["queue:read"]).await;

    // Radarr, scoped: totals and pages count kids rows only, newest
    // first by default and oldest first when ascending.
    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?page=1&pageSize=2",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    assert_eq!(
        ids(body["records"].as_array().unwrap()),
        vec![k_failed.id, k_imported.id],
        "{body}"
    );
    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?page=2&pageSize=2",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(ids(records), vec![k_grabbed.id], "{body}");
    assert_eq!(records[0]["downloadId"], "kids-hash", "{body}");
    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?page=1&pageSize=2&sortDirection=ascending",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    assert_eq!(
        ids(body["records"].as_array().unwrap()),
        vec![k_grabbed.id, k_imported.id],
        "{body}"
    );

    // The client-download and movie filters stay inside the scope: the
    // same client id in the other library is not counted, and naming
    // the other library's download or movie matches nothing.
    for (query, want) in [
        ("downloadId=kids-hash".to_owned(), 2),
        ("downloadId=adult-hash".to_owned(), 0),
        (format!("movieIds={adult1}"), 0),
        (format!("movieIds={kids1},{adult1}"), 1),
    ] {
        let (status, body) = app
            .with_key(
                Method::GET,
                &format!("/radarr/api/v3/history?{query}"),
                &scoped,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["totalRecords"], want, "{query}: {body}");
    }
    // Unscoped, the same client id matches in both libraries.
    let (status, body) = app
        .with_key(
            Method::GET,
            "/radarr/api/v3/history?downloadId=kids-hash",
            &owner_key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");

    // Sonarr, scoped the same way. Rows resolve their series and
    // episode through the payload and through their downloads.
    let kids_tv = db::root_folders::create_with_kind(
        &app.state.db,
        "/kids-tv".into(),
        kids.id,
        db::profiles::SHOW,
    )
    .await
    .unwrap()
    .id;
    let adult_tv = seed_show_folder(&app, "/tv").await;
    let kids_show = add_show(&app, kids_tv, 9601, "Kids Show", true).await;
    let adult_show = add_show(&app, adult_tv, 9602, "Adult Show", true).await;
    for show_id in [kids_show, adult_show] {
        seasons::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    let kids_ep1 = add_episode(&app, kids_show, 1, 1, "Pilot", &instant(1), true).await;
    let kids_ep2 = add_episode(&app, kids_show, 1, 2, "Second", &instant(2), true).await;
    let adult_ep1 = add_episode(&app, adult_show, 1, 1, "Pilot", &instant(1), true).await;
    let kids_dl = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id: kids_show,
            episode_ids: vec![kids_ep1],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "kids-tv-hash".into(),
            release_title: "Kids.Show.S01E01-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 1_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let adult_dl = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id: adult_show,
            episode_ids: vec![adult_ep1],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "adult-tv-hash".into(),
            release_title: "Adult.Show.S01E01-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 1_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let s_grabbed = db::history::record_grabbed_show(
        &app.state.db,
        None,
        None,
        json!({ "downloadId": kids_dl.id }).to_string(),
    )
    .await
    .unwrap();
    let s_imported = db::history::record_imported_show(
        &app.state.db,
        None,
        None,
        json!({ "episodeIds": [kids_ep2] }).to_string(),
    )
    .await
    .unwrap();
    let s_failed = db::history::record_failed_show(
        &app.state.db,
        None,
        None,
        json!({
            "showId": kids_show,
            "episodeIds": [kids_ep1],
            "clientDownloadId": "kids-tv-hash",
        })
        .to_string(),
    )
    .await
    .unwrap();
    let s_unresolved = db::history::record_grabbed_show(&app.state.db, None, None, "{}".into())
        .await
        .unwrap();
    db::history::record_grabbed_show(
        &app.state.db,
        None,
        None,
        json!({ "downloadId": adult_dl.id }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_imported_show(
        &app.state.db,
        None,
        None,
        json!({ "showId": adult_show, "episodeIds": [adult_ep1] }).to_string(),
    )
    .await
    .unwrap();

    // Scoped Sonarr history: only the three resolvable kids rows count;
    // the unresolved row and every adult row stay out, in both orders.
    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/history?page=1&pageSize=2",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(ids(records), vec![s_failed.id, s_imported.id], "{body}");
    assert!(records.iter().all(|r| r["seriesId"] == kids_show), "{body}");
    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/history?page=2&pageSize=2",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    let records = body["records"].as_array().unwrap();
    assert_eq!(ids(records), vec![s_grabbed.id], "{body}");
    assert_eq!(records[0]["episodeId"], kids_ep1, "{body}");
    assert_eq!(records[0]["seriesId"], kids_show, "{body}");
    assert_eq!(records[0]["downloadId"], "kids-tv-hash", "{body}");
    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/history?page=1&pageSize=2&sortDirection=ascending",
            &scoped,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 3, "{body}");
    assert_eq!(
        ids(body["records"].as_array().unwrap()),
        vec![s_grabbed.id, s_imported.id],
        "{body}"
    );

    // Series, episode and download filters cannot reach the other
    // library through a scoped key, however they would resolve.
    for (query, want) in [
        (format!("seriesIds={adult_show}"), 0),
        (format!("seriesIds={kids_show}"), 3),
        (format!("episodeId={adult_ep1}"), 0),
        (format!("episodeId={kids_ep2}"), 1),
        (format!("episodeId={kids_ep1}"), 2),
        ("downloadId=adult-tv-hash".to_owned(), 0),
        ("downloadId=kids-tv-hash".to_owned(), 2),
    ] {
        let (status, body) = app
            .with_key(
                Method::GET,
                &format!("/sonarr/api/v3/history?{query}"),
                &scoped,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert_eq!(body["totalRecords"], want, "{query}: {body}");
    }

    // Unscoped, all six rows read, the unresolved one with ids 0.
    let (status, body) = app
        .with_key(
            Method::GET,
            "/sonarr/api/v3/history?pageSize=100",
            &owner_key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 6, "{body}");
    let unresolved = body["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == s_unresolved.id)
        .expect("the unresolved row");
    assert_eq!(unresolved["seriesId"], 0, "{body}");
    assert_eq!(unresolved["episodeId"], 0, "{body}");
    let (status, body) = app
        .with_key(
            Method::GET,
            &format!("/sonarr/api/v3/history?seriesIds={adult_show}"),
            &owner_key,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 2, "{body}");
}
