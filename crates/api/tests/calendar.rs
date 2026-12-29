//! Native calendar (`GET /api/v1/calendar`, issue #685): movie releases,
//! episode air dates, window filtering and library scoping.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{
    episodes, quality_profiles, role_permissions, roles, seasons, shows, user_role_libraries,
    user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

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
        let mut app = Self {
            router: router(state.clone()),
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
            .filter_map(|value| value.to_str().ok())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(
        &self,
        path: &str,
        cookie: Option<&str>,
        key: Option<&str>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self.send(Method::GET, path, cookie, key, None).await;
        (status, body)
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let (status, _, reply) = self
            .send(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(cookie),
                None,
                Some(json!({ "name": "Calendar", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    /// An API key owned by a member whose `library:read` grant covers only
    /// `library_id`.
    async fn scoped_key(&self, email: &str, library_id: i32) -> String {
        self.state.policy.admit_next_signup(email);
        let (status, cookie, body) = self
            .send(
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
        role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set("library:read".into()),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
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
        self.create_key(&cookie, &["library:read"]).await
    }
}

async fn seed_profile(app: &App) -> i32 {
    quality_profiles::ActiveModel {
        name: Set("Calendar".into()),
        upgrade_allowed: Set(true),
        cutoff_quality_id: Set(7),
        items: Set(json!([])),
        language: Set("any".into()),
        min_format_score: Set(0),
        cutoff_format_score: Set(0),
        min_upgrade_format_score: Set(1),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

struct MovieSeed<'a> {
    tmdb_id: i32,
    title: &'a str,
    in_cinemas: Option<&'a str>,
    digital: Option<&'a str>,
    physical: Option<&'a str>,
    poster_path: Option<&'a str>,
}

async fn seed_movie(app: &App, folder_id: i32, profile_id: i32, seed: MovieSeed<'_>) -> i32 {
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
                overview: None,
                runtime: Some(100),
                status: "announced".into(),
                in_cinemas: seed.in_cinemas.map(str::to_owned),
                digital_release: seed.digital.map(str::to_owned),
                physical_release: seed.physical.map(str::to_owned),
                poster_path: seed.poster_path.map(str::to_owned),
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder_id,
            folder_name: seed.title.into(),
            monitored: true,
            minimum_availability: "announced".into(),
        },
        &[profile_id],
        &[],
    )
    .await
    .unwrap()
    .model
    .id
}

async fn seed_show(app: &App, folder_id: i32, tvdb_id: i32, title: &str) -> i32 {
    shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        sort_title: Set(title.to_lowercase()),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set(title.into()),
        monitored: Set(true),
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

async fn seed_season(app: &App, show_id: i32, season_number: i32) {
    seasons::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(season_number),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn seed_episode(
    app: &App,
    show_id: i32,
    season: i32,
    number: i32,
    title: &str,
    air_date_utc: Option<&str>,
    air_date: Option<&str>,
) -> i32 {
    episodes::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(season),
        episode_number: Set(number),
        title: Set(title.into()),
        air_date: Set(air_date.map(str::to_owned)),
        air_date_utc: Set(air_date_utc.map(str::to_owned)),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

fn dates(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["date"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn calendar_lists_releases_and_air_dates_in_the_window() {
    let app = App::new().await;
    let library_id = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let movie_folder = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\movies".into(),
        library_id,
        db::profiles::MOVIE,
    )
    .await
    .unwrap()
    .id;
    let show_folder = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\shows".into(),
        library_id,
        db::profiles::SHOW,
    )
    .await
    .unwrap()
    .id;
    let profile_id = seed_profile(&app).await;
    let movie_id = seed_movie(
        &app,
        movie_folder,
        profile_id,
        MovieSeed {
            tmdb_id: 101,
            title: "Alpha Movie",
            in_cinemas: Some("2026-03-02"),
            digital: Some("2026-03-15"),
            physical: Some("2026-04-01"),
            poster_path: Some("/alpha.jpg"),
        },
    )
    .await;
    let show_id = seed_show(&app, show_folder, 201, "Default Show").await;
    seed_season(&app, show_id, 1).await;
    let episode_id = seed_episode(
        &app,
        show_id,
        1,
        1,
        "Pilot",
        Some("2026-03-05T20:00:00Z"),
        None,
    )
    .await;
    seed_episode(
        &app,
        show_id,
        1,
        2,
        "Spring Break",
        None,
        Some("2026-03-20"),
    )
    .await;
    seed_episode(
        &app,
        show_id,
        1,
        3,
        "Next Month",
        Some("2026-04-02T20:00:00Z"),
        None,
    )
    .await;

    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-01&end=2026-03-31",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = body.as_array().unwrap();
    assert_eq!(events.len(), 4, "{body}");
    assert_eq!(
        dates(events),
        vec!["2026-03-02", "2026-03-05", "2026-03-15", "2026-03-20"]
    );

    assert_eq!(events[0]["kind"], "movie", "{body}");
    assert_eq!(events[0]["movieId"], movie_id, "{body}");
    assert_eq!(events[0]["title"], "Alpha Movie", "{body}");
    assert_eq!(events[0]["year"], 2026, "{body}");
    assert_eq!(events[0]["releaseType"], "cinema", "{body}");
    assert_eq!(events[0]["posterPath"], "/alpha.jpg", "{body}");

    assert_eq!(events[1]["kind"], "episode", "{body}");
    assert_eq!(events[1]["showId"], show_id, "{body}");
    assert_eq!(events[1]["episodeId"], episode_id, "{body}");
    assert_eq!(events[1]["title"], "Default Show", "{body}");
    assert_eq!(events[1]["seasonNumber"], 1, "{body}");
    assert_eq!(events[1]["episodeNumber"], 1, "{body}");
    assert_eq!(events[1]["episodeTitle"], "Pilot", "{body}");
    assert!(events[1]["posterPath"].is_null(), "{body}");

    assert_eq!(events[2]["releaseType"], "digital", "{body}");
    assert_eq!(events[3]["episodeTitle"], "Spring Break", "{body}");

    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-02&end=2026-03-02",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["releaseType"], "cinema", "{body}");

    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-01&end=2026-03-31",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn calendar_shows_only_readable_libraries_and_requires_library_read() {
    let app = App::new().await;
    let default_library = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let kids_library = db::libraries::create(&app.state.db, "Kids".into())
        .await
        .unwrap()
        .library
        .id;
    let default_movies = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\main-movies".into(),
        default_library,
        db::profiles::MOVIE,
    )
    .await
    .unwrap()
    .id;
    let default_shows = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\main-shows".into(),
        default_library,
        db::profiles::SHOW,
    )
    .await
    .unwrap()
    .id;
    let kids_movies = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\kids-movies".into(),
        kids_library,
        db::profiles::MOVIE,
    )
    .await
    .unwrap()
    .id;
    let kids_shows = db::root_folders::create_with_kind(
        &app.state.db,
        "C:\\library\\kids-shows".into(),
        kids_library,
        db::profiles::SHOW,
    )
    .await
    .unwrap()
    .id;
    let profile_id = seed_profile(&app).await;
    seed_movie(
        &app,
        default_movies,
        profile_id,
        MovieSeed {
            tmdb_id: 301,
            title: "Main Movie",
            in_cinemas: None,
            digital: Some("2026-03-04"),
            physical: None,
            poster_path: None,
        },
    )
    .await;
    let kids_movie = seed_movie(
        &app,
        kids_movies,
        profile_id,
        MovieSeed {
            tmdb_id: 302,
            title: "Kids Movie",
            in_cinemas: None,
            digital: Some("2026-03-10"),
            physical: None,
            poster_path: None,
        },
    )
    .await;
    let main_show = seed_show(&app, default_shows, 401, "Main Show").await;
    seed_season(&app, main_show, 1).await;
    seed_episode(
        &app,
        main_show,
        1,
        1,
        "Main Episode",
        Some("2026-03-06T12:00:00Z"),
        None,
    )
    .await;
    let kids_show = seed_show(&app, kids_shows, 402, "Kids Show").await;
    seed_season(&app, kids_show, 2).await;
    seed_episode(
        &app,
        kids_show,
        2,
        4,
        "Kids Episode",
        Some("2026-03-12T12:00:00Z"),
        None,
    )
    .await;

    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-01&end=2026-03-31",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 4, "{body}");

    let key = app.scoped_key("kid@example.com", kids_library).await;
    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-01&end=2026-03-31",
            None,
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = body.as_array().unwrap();
    assert_eq!(events.len(), 2, "{body}");
    assert_eq!(events[0]["kind"], "movie", "{body}");
    assert_eq!(events[0]["movieId"], kids_movie, "{body}");
    assert_eq!(events[1]["kind"], "episode", "{body}");
    assert_eq!(events[1]["showId"], kids_show, "{body}");
    assert_eq!(events[1]["episodeTitle"], "Kids Episode", "{body}");

    let wrong_key = app.create_key(&app.owner, &["queue:read"]).await;
    let (status, body) = app
        .get(
            "/api/v1/calendar?start=2026-03-01&end=2026-03-31",
            None,
            Some(&wrong_key),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "library:read", "{body}");

    for path in [
        "/api/v1/calendar?start=2026-13-01",
        "/api/v1/calendar?start=2026-03-31&end=2026-03-01",
    ] {
        let (status, body) = app.get(path, Some(&app.owner), None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {body}");
        assert_eq!(body["code"], "validation", "{path}: {body}");
    }
}
