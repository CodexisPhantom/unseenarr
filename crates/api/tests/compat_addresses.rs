//! Named compatibility addresses (#691): CRUD, profile selection, per-address
//! library views, partial delete, queue/history scoping and profile attach.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::downloads::{NewDownload, NewShowDownload};
use db::entities::{
    episode_file_episodes, episode_files, episodes, movie_files, seasons, show_profiles, shows,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const EMPTY_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel></channel>
</rss>"#;

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _db_dir: TempDir,
    media: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let router = router(state.clone());
        let media = TempDir::new().unwrap();
        let mut app = Self {
            router,
            state,
            owner: String::new(),
            _db_dir: db_dir,
            media,
        };
        let (status, cookie, body) = app
            .api(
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

    async fn api(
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
            .find(|c| c.contains("session_token="))
            .map(|c| c.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, cookie, value)
    }

    async fn owner_call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self.api(method, path, Some(&self.owner), None, body).await;
        (status, body)
    }

    async fn key_call(
        &self,
        method: Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self.api(method, path, None, Some(key), body).await;
        (status, body)
    }

    async fn create_key(&self, permissions: &[&str]) -> String {
        let (status, _, reply) = self
            .api(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(&self.owner),
                None,
                Some(json!({ "name": "Seerr", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    async fn profile(&self, name: &str, kind: &str) -> i32 {
        db::profiles::create(
            &self.state.db,
            db::profiles::Values {
                name: name.to_owned(),
                media_kind: kind.to_owned(),
                upgrade_allowed: true,
                cutoff_quality_id: 7,
                items: json!([]),
                language: "any".to_owned(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_format_score: 1,
                protocol_preference: None,
                quality_sizes: None,
                format_scores: Vec::new(),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn address(&self, kind: &str, slug: &str, profile_ids: &[i32]) -> i32 {
        let (status, body) = self
            .owner_call(
                Method::POST,
                "/api/v1/compat-addresses",
                Some(json!({
                    "mediaKind": kind,
                    "slug": slug,
                    "profileIds": profile_ids,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_i64().unwrap() as i32
    }
}

async fn movie_folder(app: &App) -> (i32, String) {
    let path = app.media.path().join("movies");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.to_string_lossy().into_owned();
    let folder = db::root_folders::create(&app.state.db, path.clone())
        .await
        .unwrap();
    (folder.id, path)
}

async fn show_folder(app: &App) -> (i32, String) {
    let path = app.media.path().join("tv");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.to_string_lossy().into_owned();
    let folder = db::root_folders::create_for_kind(&app.state.db, path.clone(), db::profiles::SHOW)
        .await
        .unwrap();
    (folder.id, path)
}

async fn seed_movie(
    app: &App,
    folder_id: i32,
    root_path: &str,
    tmdb_id: i32,
    title: &str,
    profile_ids: &[i32],
) -> i32 {
    let movie = db::movies::create(
        &app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id,
                imdb_id: None,
                title: title.to_owned(),
                original_title: None,
                original_language: None,
                sort_title: title.to_lowercase(),
                year: 2020,
                overview: None,
                runtime: Some(100),
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder_id,
            folder_name: title.to_owned(),
            monitored: true,
            minimum_availability: "released".into(),
        },
        profile_ids,
        &[],
    )
    .await
    .unwrap();
    std::fs::create_dir_all(format!("{root_path}/{title}")).unwrap();
    movie.model.id
}

async fn give_movie_file(
    app: &App,
    root_path: &str,
    movie_id: i32,
    profile_id: i32,
    relative_path: &str,
) -> (i32, String) {
    let movie = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let link = movie
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == profile_id)
        .unwrap();
    let file = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(relative_path.to_owned()),
        size: Set(1_000),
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
    let path = format!("{root_path}/{}/{relative_path}", movie.model.folder_name);
    if let Some(parent) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, b"video").unwrap();
    (file.id, path)
}

struct SeededShow {
    id: i32,
    episode_id: i32,
    hd_link: i32,
    uhd_link: i32,
    hd_file: i32,
    uhd_file: i32,
    hd_path: String,
    uhd_path: String,
}

async fn seed_show(
    app: &App,
    folder_id: i32,
    root_path: &str,
    tvdb_id: i32,
    title: &str,
    hd_profile: i32,
    uhd_profile: i32,
) -> SeededShow {
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        tmdb_id: Set(Some(tvdb_id)),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        sort_title: Set(title.to_lowercase()),
        year: Set(2020),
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
    .unwrap();
    let hd_link = show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(hd_profile),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let uhd_link = show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(uhd_profile),
        is_primary: Set(false),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episode = episodes::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        episode_number: Set(1),
        title: Set("Pilot".into()),
        air_date_utc: Set(Some("2020-01-01T12:00:00Z".into())),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    std::fs::create_dir_all(format!("{root_path}/{title}/Season 01")).unwrap();
    let hd_rel = "Season 01/episode-hd.mkv";
    let uhd_rel = "Season 01/episode-uhd.mkv";
    let hd_path = format!("{root_path}/{title}/{hd_rel}");
    let uhd_path = format!("{root_path}/{title}/{uhd_rel}");
    std::fs::write(&hd_path, b"hd").unwrap();
    std::fs::write(&uhd_path, b"uhd").unwrap();
    let hd_file = episode_files::ActiveModel {
        show_id: Set(show.id),
        relative_path: Set(hd_rel.into()),
        size: Set(1_000),
        quality_id: Set(3),
        show_profile_id: Set(Some(hd_link.id)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let uhd_file = episode_files::ActiveModel {
        show_id: Set(show.id),
        relative_path: Set(uhd_rel.into()),
        size: Set(2_000),
        quality_id: Set(3),
        show_profile_id: Set(Some(uhd_link.id)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for file_id in [hd_file.id, uhd_file.id] {
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file_id),
            episode_id: Set(episode.id),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    SeededShow {
        id: show.id,
        episode_id: episode.id,
        hd_link: hd_link.id,
        uhd_link: uhd_link.id,
        hd_file: hd_file.id,
        uhd_file: uhd_file.id,
        hd_path,
        uhd_path,
    }
}

fn profile_ids(body: &Value) -> Vec<i32> {
    body.as_array()
        .unwrap()
        .iter()
        .map(|profile| profile["id"].as_i64().unwrap() as i32)
        .collect()
}

fn movie_ids(body: &Value) -> Vec<i32> {
    body.as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["id"].as_i64().unwrap() as i32)
        .collect()
}

#[tokio::test]
async fn address_crud_enforces_permissions_kind_and_unique_profiles() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    let show = app.profile("Show HD", "show").await;

    let reader = app.create_key(&["settings:read"]).await;
    let (status, body) = app
        .key_call(
            Method::POST,
            "/api/v1/compat-addresses",
            &reader,
            Some(json!({ "mediaKind": "movie", "slug": "hd", "profileIds": [hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = app
        .key_call(Method::GET, "/api/v1/compat-addresses", &reader, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let manager = app.create_key(&["settings:manage"]).await;
    let (status, body) = app
        .key_call(Method::GET, "/api/v1/compat-addresses", &manager, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let id = app.address("movie", "HD", &[hd]).await;
    let (status, body) = app
        .owner_call(
            Method::POST,
            "/api/v1/compat-addresses",
            Some(json!({ "mediaKind": "movie", "slug": "other", "profileIds": [hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "profile_taken");
    let (status, body) = app
        .owner_call(
            Method::POST,
            "/api/v1/compat-addresses",
            Some(json!({ "mediaKind": "movie", "slug": "bad", "profileIds": [show] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = app
        .owner_call(
            Method::POST,
            "/api/v1/compat-addresses",
            Some(json!({ "mediaKind": "movie", "slug": "empty", "profileIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = app
        .owner_call(
            Method::POST,
            "/api/v1/compat-addresses",
            Some(json!({ "mediaKind": "movie", "slug": "hd", "profileIds": [uhd] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "slug_taken");

    let (status, body) = app
        .owner_call(
            Method::PUT,
            &format!("/api/v1/compat-addresses/{id}"),
            Some(json!({ "mediaKind": "movie", "slug": "hd", "profileIds": [uhd, hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body["profiles"]), vec![uhd, hd]);
    let (status, body) = app
        .owner_call(Method::GET, "/api/v1/compat-addresses", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body[0]["profiles"]), vec![uhd, hd]);
    let (status, body) = app
        .owner_call(
            Method::PUT,
            &format!("/api/v1/compat-addresses/{id}"),
            Some(json!({ "mediaKind": "show", "slug": "hd", "profileIds": [uhd] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation");
    let (status, _) = app
        .owner_call(
            Method::DELETE,
            &format!("/api/v1/compat-addresses/{id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn movie_addresses_scope_views_profiles_and_attach_existing_movies() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let anime = app.profile("Anime HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    // Address order puts Anime first; the file preference must choose HD.
    app.address("movie", "main", &[anime, hd]).await;
    app.address("movie", "4k", &[uhd]).await;

    let (folder_id, root_path) = movie_folder(&app).await;
    let m1 = seed_movie(
        &app,
        folder_id,
        &root_path,
        601,
        "Movie One",
        &[hd, anime, uhd],
    )
    .await;
    let (_, hd_file_path) = give_movie_file(&app, &root_path, m1, hd, "hd.mkv").await;
    let hd_file_id = db::movies::find(&app.state.db, m1)
        .await
        .unwrap()
        .unwrap()
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == hd)
        .unwrap()
        .file_id
        .unwrap();
    let m2 = seed_movie(&app, folder_id, &root_path, 602, "Movie Two", &[hd]).await;

    let key = app
        .create_key(&[
            "library:read",
            "library:add",
            "library:edit",
            "library:delete",
            "profiles:read",
            "settings:read",
        ])
        .await;

    let (status, body) = app
        .key_call(
            Method::GET,
            "/radarr/main/api/v3/qualityprofile",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body), vec![anime, hd]);
    let (status, body) = app
        .key_call(Method::GET, "/radarr/4k/api/v3/qualityprofile", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body), vec![uhd]);

    let (status, body) = app
        .key_call(Method::GET, "/radarr/main/api/v3/movie", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(movie_ids(&body), vec![m1, m2]);
    let main_m1 = body
        .as_array()
        .unwrap()
        .iter()
        .find(|movie| movie["id"] == m1)
        .unwrap();
    assert_eq!(main_m1["qualityProfileId"], hd, "{body}");
    assert_eq!(main_m1["hasFile"], true, "{body}");
    assert_eq!(main_m1["movieFile"]["id"], hd_file_id, "{body}");

    let (status, body) = app
        .key_call(Method::GET, "/radarr/4k/api/v3/movie", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(movie_ids(&body), vec![m1]);
    assert_eq!(body[0]["qualityProfileId"], uhd, "{body}");
    assert_eq!(body[0]["hasFile"], false, "{body}");

    let (status, body) = app
        .key_call(
            Method::GET,
            "/radarr/4k/api/v3/movie/lookup?term=tmdb:601",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["id"], m1, "{body}");
    assert_eq!(body[0]["qualityProfileId"], uhd, "{body}");
    let (status, body) = app
        .key_call(
            Method::GET,
            &format!("/radarr/4k/api/v3/movie/{m2}"),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // An add on 4K for a movie with no 4K profile attaches it instead of
    // failing as a duplicate; a second add is now a duplicate.
    let add = json!({
        "tmdbId": 602,
        "qualityProfileId": uhd,
        "rootFolderPath": root_path,
        "monitored": true,
    });
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/4k/api/v3/movie",
            &key,
            Some(add.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["id"], m2, "{body}");
    assert_eq!(body["qualityProfileId"], uhd, "{body}");
    let stored = db::movies::find(&app.state.db, m2).await.unwrap().unwrap();
    let profiles: Vec<i32> = stored
        .profiles
        .iter()
        .map(|link| link.quality_profile_id)
        .collect();
    assert!(
        profiles.contains(&hd) && profiles.contains(&uhd),
        "{profiles:?}"
    );
    let (status, body) = app
        .key_call(Method::POST, "/radarr/4k/api/v3/movie", &key, Some(add))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Adding another address's profile through this address is refused.
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/4k/api/v3/movie",
            &key,
            Some(json!({
                "tmdbId": 999,
                "qualityProfileId": hd,
                "rootFolderPath": root_path,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Removing a profile from the address changes no title and no file.
    let (_, addresses) = app
        .owner_call(Method::GET, "/api/v1/compat-addresses", None)
        .await;
    let main_id = addresses
        .as_array()
        .unwrap()
        .iter()
        .find(|address| address["slug"] == "main")
        .unwrap()["id"]
        .as_i64()
        .unwrap() as i32;
    let (status, body) = app
        .owner_call(
            Method::PUT,
            &format!("/api/v1/compat-addresses/{main_id}"),
            Some(json!({ "mediaKind": "movie", "slug": "main", "profileIds": [hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = db::movies::find(&app.state.db, m1).await.unwrap().unwrap();
    assert_eq!(stored.profiles.len(), 3);
    assert!(std::path::Path::new(&hd_file_path).exists());
    let (status, _) = app
        .owner_call(
            Method::DELETE,
            &format!("/api/v1/compat-addresses/{main_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stored = db::movies::find(&app.state.db, m1).await.unwrap().unwrap();
    assert_eq!(stored.profiles.len(), 3);
    assert!(std::path::Path::new(&hd_file_path).exists());
}

#[tokio::test]
async fn movie_address_delete_detaches_only_its_profiles_and_files() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    app.address("movie", "hd", &[hd]).await;
    app.address("movie", "4k", &[uhd]).await;
    let (folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(&app, folder_id, &root_path, 701, "Delete Me", &[hd, uhd]).await;
    let (_, hd_path) = give_movie_file(&app, &root_path, movie_id, hd, "hd.mkv").await;
    let (_, uhd_path) = give_movie_file(&app, &root_path, movie_id, uhd, "uhd.mkv").await;
    let key = app
        .create_key(&[
            "library:read",
            "library:delete",
            "queue:read",
            "profiles:read",
        ])
        .await;

    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/radarr/4k/api/v3/movie/{movie_id}?deleteFiles=true"),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(std::path::Path::new(&hd_path).exists());
    assert!(!std::path::Path::new(&uhd_path).exists());
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored
            .profiles
            .iter()
            .map(|link| link.quality_profile_id)
            .collect::<Vec<_>>(),
        vec![hd]
    );
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].relative_path, "hd.mkv");

    // Deleting through the last address removes the title itself.
    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/radarr/hd/api/v3/movie/{movie_id}?deleteFiles=true"),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        db::movies::find(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!std::path::Path::new(&hd_path).exists());
}

#[tokio::test]
async fn show_addresses_scope_views_files_queue_history_and_delete() {
    let app = App::new().await;
    let hd = app.profile("HD", "show").await;
    let anime = app.profile("Anime HD", "show").await;
    let uhd = app.profile("4K", "show").await;
    app.address("show", "main", &[anime, hd]).await;
    app.address("show", "4k", &[uhd]).await;
    let (folder_id, root_path) = show_folder(&app).await;
    let seeded = seed_show(&app, folder_id, &root_path, 801, "Show One", hd, uhd).await;
    // Add the anime profile to the same show without a file (primary stays HD).
    let anime_link = show_profiles::ActiveModel {
        show_id: Set(seeded.id),
        quality_profile_id: Set(anime),
        is_primary: Set(false),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let _ = anime_link;

    let key = app
        .create_key(&[
            "library:read",
            "library:add",
            "library:edit",
            "library:delete",
            "profiles:read",
            "queue:read",
        ])
        .await;

    let (status, body) = app
        .key_call(
            Method::GET,
            "/sonarr/main/api/v3/qualityprofile",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body), vec![anime, hd]);
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/4k/api/v3/qualityprofile", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(profile_ids(&body), vec![uhd]);

    let (status, body) = app
        .key_call(Method::GET, "/sonarr/main/api/v3/series", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["qualityProfileId"], hd, "{body}");
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/4k/api/v3/series", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["qualityProfileId"], uhd, "{body}");

    let (status, body) = app
        .key_call(
            Method::GET,
            &format!(
                "/sonarr/main/api/v3/episode?seriesId={}&includeEpisodeFile=true",
                seeded.id
            ),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["episodeFile"]["id"], seeded.hd_file, "{body}");
    let (status, body) = app
        .key_call(
            Method::GET,
            &format!(
                "/sonarr/4k/api/v3/episode?seriesId={}&includeEpisodeFile=true",
                seeded.id
            ),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["episodeFile"]["id"], seeded.uhd_file, "{body}");

    let hd_dl = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id: seeded.id,
            show_profile_id: Some(seeded.hd_link),
            episode_ids: vec![seeded.episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "show-hd".into(),
            release_title: "Show.S01E01.HD".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 10,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    let uhd_dl = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id: seeded.id,
            show_profile_id: Some(seeded.uhd_link),
            episode_ids: vec![seeded.episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "show-uhd".into(),
            release_title: "Show.S01E01.UHD".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 20,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/4k/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["id"], uhd_dl.id, "{body}");
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/main/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["id"], hd_dl.id, "{body}");

    db::history::record_grabbed_show(
        &app.state.db,
        Some(seeded.id),
        Some(seeded.episode_id),
        json!({ "downloadId": hd_dl.id, "releaseTitle": "Show.S01E01.HD" }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_grabbed_show(
        &app.state.db,
        Some(seeded.id),
        Some(seeded.episode_id),
        json!({ "downloadId": uhd_dl.id, "releaseTitle": "Show.S01E01.UHD" }).to_string(),
    )
    .await
    .unwrap();
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/4k/api/v3/history", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(
        body["records"][0]["sourceTitle"], "Show.S01E01.UHD",
        "{body}"
    );
    let (status, body) = app
        .key_call(Method::GET, "/sonarr/main/api/v3/history", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(
        body["records"][0]["sourceTitle"], "Show.S01E01.HD",
        "{body}"
    );
}

#[tokio::test]
async fn show_address_add_attaches_missing_profile_to_existing_show() {
    let app = App::new().await;
    let hd = app.profile("HD", "show").await;
    let uhd = app.profile("4K", "show").await;
    app.address("show", "hd", &[hd]).await;
    app.address("show", "4k", &[uhd]).await;
    let (folder_id, root_path) = show_folder(&app).await;
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(802)),
        tmdb_id: Set(Some(802)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Existing Show".into()),
        sort_title: Set("existing show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("Existing Show".into()),
        monitored: Set(true),
        root_folder_id: Set(folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(hd),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let key = app
        .create_key(&["library:read", "library:add", "profiles:read"])
        .await;
    let add = json!({
        "tvdbId": 802,
        "qualityProfileId": uhd,
        "rootFolderPath": root_path,
        "monitored": true,
    });
    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/4k/api/v3/series",
            &key,
            Some(add.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["id"], show.id, "{body}");
    assert_eq!(body["qualityProfileId"], uhd, "{body}");
    let links = db::shows::profiles_of(&app.state.db, show.id)
        .await
        .unwrap();
    assert!(links.iter().any(|link| link.quality_profile_id == uhd));
    let (status, body) = app
        .key_call(Method::POST, "/sonarr/4k/api/v3/series", &key, Some(add))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn show_address_delete_detaches_only_its_profiles_and_files() {
    let app = App::new().await;
    let hd = app.profile("HD", "show").await;
    let uhd = app.profile("4K", "show").await;
    app.address("show", "hd", &[hd]).await;
    app.address("show", "4k", &[uhd]).await;
    let (folder_id, root_path) = show_folder(&app).await;
    let seeded = seed_show(&app, folder_id, &root_path, 901, "Show Delete", hd, uhd).await;
    let key = app
        .create_key(&["library:read", "library:delete", "profiles:read"])
        .await;

    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/sonarr/4k/api/v3/series/{}?deleteFiles=true", seeded.id),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(std::path::Path::new(&seeded.hd_path).exists());
    assert!(!std::path::Path::new(&seeded.uhd_path).exists());
    let stored = db::shows::find(&app.state.db, seeded.id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.id == seeded.id);
    let links = db::shows::profiles_of(&app.state.db, seeded.id)
        .await
        .unwrap();
    assert_eq!(
        links
            .iter()
            .map(|link| link.quality_profile_id)
            .collect::<Vec<_>>(),
        vec![hd]
    );
    let files = db::shows::files_of(&app.state.db, seeded.id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, seeded.hd_file);

    // The last address's delete removes the show itself.
    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/sonarr/hd/api/v3/series/{}?deleteFiles=true", seeded.id),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        db::shows::find(&app.state.db, seeded.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!std::path::Path::new(&seeded.hd_path).exists());
}

#[tokio::test]
async fn movie_address_queue_and_history_cover_only_its_profiles() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    app.address("movie", "hd", &[hd]).await;
    app.address("movie", "4k", &[uhd]).await;
    let (folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(&app, folder_id, &root_path, 751, "Queue Movie", &[hd, uhd]).await;
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let hd_link = stored
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == hd)
        .unwrap()
        .id;
    let uhd_link = stored
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == uhd)
        .unwrap()
        .id;
    let hd_dl = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(hd_link),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "movie-hd".into(),
            release_title: "Queue.Movie.HD".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    let uhd_dl = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(uhd_link),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "movie-uhd".into(),
            release_title: "Queue.Movie.UHD".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 20,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    db::history::record_grabbed(
        &app.state.db,
        movie_id,
        json!({ "downloadId": hd_dl.id, "releaseTitle": "Queue.Movie.HD" }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_grabbed(
        &app.state.db,
        movie_id,
        json!({ "downloadId": uhd_dl.id, "releaseTitle": "Queue.Movie.UHD" }).to_string(),
    )
    .await
    .unwrap();

    let key = app.create_key(&["queue:read", "library:read"]).await;
    let (status, body) = app
        .key_call(Method::GET, "/radarr/4k/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["id"], uhd_dl.id, "{body}");
    let (status, body) = app
        .key_call(Method::GET, "/radarr/hd/api/v3/queue", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["id"], hd_dl.id, "{body}");

    let (status, body) = app
        .key_call(Method::GET, "/radarr/4k/api/v3/history", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(
        body["records"][0]["sourceTitle"], "Queue.Movie.UHD",
        "{body}"
    );
    let (status, body) = app
        .key_call(Method::GET, "/radarr/hd/api/v3/history", &key, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(
        body["records"][0]["sourceTitle"], "Queue.Movie.HD",
        "{body}"
    );
}

async fn mount_movie_indexer(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(JACKETT_CAPS),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(EMPTY_FEED),
        )
        .mount(server)
        .await;
}

async fn add_movie_indexer(app: &App, server: &MockServer) {
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Alpha".into(),
            kind: "torznab".into(),
            url: format!("{}/api", server.uri()),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new("key")),
            categories: json!([2000]),
            tv_categories: json!([5000]),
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
    .unwrap();
}

async fn movie_indexer_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.split('&').any(|part| part == "t=movie"))
        })
        .count()
}

#[tokio::test]
async fn named_addresses_authenticate_before_404_and_route_their_feeds() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    app.address("movie", "hd", &[hd]).await;
    app.address("show", "hd", &[show_hd]).await;
    let (movie_folder_id, movie_root) = movie_folder(&app).await;
    seed_movie(
        &app,
        movie_folder_id,
        &movie_root,
        1401,
        "Feed Movie",
        &[hd],
    )
    .await;
    let show_other = app.profile("Show Other", "show").await;
    let (show_folder_id, show_root) = show_folder(&app).await;
    seed_show(
        &app,
        show_folder_id,
        &show_root,
        1402,
        "Feed Show",
        show_hd,
        show_other,
    )
    .await;

    for path in [
        "/radarr/nope/api/v3/movie",
        "/radarr/nope/feed/v3/calendar/radarr.ics",
        "/sonarr/nope/feed/v3/calendar/sonarr.ics",
    ] {
        let (status, _, body) = app.api(Method::GET, path, None, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
    }

    let key = app.create_key(&["library:read"]).await;
    for path in [
        "/radarr/nope/api/v3/movie",
        "/radarr/nope/feed/v3/calendar/radarr.ics",
        "/sonarr/nope/feed/v3/calendar/sonarr.ics",
    ] {
        let (status, _, body) = app.api(Method::GET, path, None, Some(&key), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    let (status, _, _) = app
        .api(
            Method::GET,
            "/radarr/hd/feed/v3/calendar/radarr.ics?pastDays=100000&futureDays=100000",
            None,
            Some(&key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = app
        .api(
            Method::GET,
            "/sonarr/hd/feed/v3/calendar/sonarr.ics?pastDays=100000&futureDays=100000",
            None,
            Some(&key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn named_attach_keeps_shared_fields_and_rejects_invalid_tags_before_writing() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    let show_uhd = app.profile("Show 4K", "show").await;
    app.address("movie", "4k", &[uhd]).await;
    app.address("show", "4k", &[show_uhd]).await;
    let (movie_folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(
        &app,
        movie_folder_id,
        &root_path,
        1501,
        "Keep Fields",
        &[hd],
    )
    .await;
    let tag = db::tags::create(&app.state.db, "keep".into())
        .await
        .unwrap();
    db::movies::update(
        &app.state.db,
        movie_id,
        db::movies::Patch {
            monitored: Some(true),
            minimum_availability: Some("released".into()),
            tags: Some(vec![tag.id]),
            primary_profile_id: None,
        },
    )
    .await
    .unwrap();
    let key = app
        .create_key(&[
            "library:read",
            "library:add",
            "library:edit",
            "profiles:read",
        ])
        .await;
    let add = json!({
        "tmdbId": 1501,
        "qualityProfileId": uhd,
        "rootFolderPath": root_path,
        "monitored": false,
        "minimumAvailability": "announced",
        "tags": [9999],
    });
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/4k/api/v3/movie",
            &key,
            Some(add.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["propertyName"], "tags");
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !stored
            .profiles
            .iter()
            .any(|link| link.quality_profile_id == uhd)
    );

    let mut valid = add.clone();
    valid["tags"] = json!([]);
    let (status, body) = app
        .key_call(Method::POST, "/radarr/4k/api/v3/movie", &key, Some(valid))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.model.monitored, "attach changed monitored");
    assert_eq!(stored.model.minimum_availability, "released");
    assert_eq!(stored.tags, vec![tag.id]);
    assert!(
        stored
            .profiles
            .iter()
            .any(|link| link.quality_profile_id == uhd)
    );

    let (show_folder_id, show_root) = show_folder(&app).await;
    let show_id = shows::ActiveModel {
        tvdb_id: Set(Some(1599)),
        tmdb_id: Set(Some(1599)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Keep Show".into()),
        sort_title: Set("keep show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("Keep Show".into()),
        monitored: Set(true),
        root_folder_id: Set(show_folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    show_profiles::ActiveModel {
        show_id: Set(show_id.id),
        quality_profile_id: Set(show_hd),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let show_add = json!({
        "tvdbId": 1599,
        "qualityProfileId": show_uhd,
        "rootFolderPath": show_root,
        "monitored": false,
        "seriesType": "anime",
        "seasonFolder": false,
        "tags": [9999],
    });
    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/4k/api/v3/series",
            &key,
            Some(show_add.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["propertyName"], "tags");
    let links = db::shows::profiles_of(&app.state.db, show_id.id)
        .await
        .unwrap();
    assert!(!links.iter().any(|link| link.quality_profile_id == show_uhd));

    let mut show_valid = show_add;
    show_valid["tags"] = json!([]);
    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/4k/api/v3/series",
            &key,
            Some(show_valid),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let stored = db::shows::find(&app.state.db, show_id.id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.monitored, "attach changed monitored");
    assert_eq!(stored.series_type, "standard");
    assert!(stored.season_folder);
}

#[tokio::test]
async fn named_editors_attach_without_changing_primary_and_updates_scope() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let anime = app.profile("Anime HD", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    let show_anime = app.profile("Show Anime", "show").await;
    app.address("movie", "main", &[hd, anime]).await;
    app.address("show", "main", &[show_hd, show_anime]).await;
    let (movie_folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(
        &app,
        movie_folder_id,
        &root_path,
        1601,
        "Editor Movie",
        &[hd],
    )
    .await;
    let show_extra = app.profile("Show Extra", "show").await;
    let (show_folder_id, show_root) = show_folder(&app).await;
    let seeded = seed_show(
        &app,
        show_folder_id,
        &show_root,
        1602,
        "Editor Show",
        show_hd,
        show_extra,
    )
    .await;
    let key = app
        .create_key(&[
            "library:read",
            "library:add",
            "library:edit",
            "library:delete",
            "profiles:read",
            "settings:read",
        ])
        .await;

    let (status, body) = app
        .key_call(
            Method::PUT,
            "/radarr/main/api/v3/movie/editor",
            &key,
            Some(json!({ "movieIds": [movie_id], "qualityProfileId": anime, "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.model.monitored);
    let hd_link = stored
        .profiles
        .iter()
        .find(|l| l.quality_profile_id == hd)
        .unwrap();
    assert!(hd_link.is_primary, "named editor changed primary");
    assert!(
        stored
            .profiles
            .iter()
            .any(|l| l.quality_profile_id == anime)
    );

    let (status, body) = app
        .key_call(
            Method::PUT,
            "/radarr/main/api/v3/movie",
            &key,
            Some(json!({ "id": movie_id, "monitored": true })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert!(
        db::movies::find(&app.state.db, movie_id)
            .await
            .unwrap()
            .unwrap()
            .model
            .monitored
    );

    let (status, body) = app
        .key_call(
            Method::PUT,
            "/sonarr/main/api/v3/series/editor",
            &key,
            Some(json!({ "seriesIds": [seeded.id], "qualityProfileId": show_anime, "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let links = db::shows::profiles_of(&app.state.db, seeded.id)
        .await
        .unwrap();
    let primary = links
        .iter()
        .find(|l| l.quality_profile_id == show_hd)
        .unwrap();
    assert!(primary.is_primary, "named editor changed primary");
    assert!(links.iter().any(|l| l.quality_profile_id == show_anime));
    assert!(
        !db::shows::find(&app.state.db, seeded.id)
            .await
            .unwrap()
            .unwrap()
            .monitored
    );

    let (status, body) = app
        .key_call(
            Method::PUT,
            "/sonarr/main/api/v3/series",
            &key,
            Some(json!({ "id": seeded.id, "monitored": true, "monitorNewItems": "none" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = db::shows::find(&app.state.db, seeded.id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.monitored);
    assert_eq!(stored.monitor_new_items, "none");

    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/main/api/v3/seasonpass",
            &key,
            Some(json!({
                "series": [{
                    "id": seeded.id,
                    "monitored": false,
                    "seasons": [{ "seasonNumber": 1, "monitored": false }],
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seasons = db::shows::seasons_of(&app.state.db, seeded.id)
        .await
        .unwrap();
    assert!(seasons.iter().all(|season| !season.monitored));

    let (status, body) = app
        .key_call(
            Method::PUT,
            "/sonarr/main/api/v3/episode/monitor",
            &key,
            Some(json!({ "episodeIds": [seeded.episode_id], "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let episode = db::shows::episodes_by_ids(&app.state.db, &[seeded.episode_id])
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert!(!episode.monitored);
}

#[tokio::test]
async fn named_history_attributes_only_recorded_profiles_and_include_flags_scope() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    let show_uhd = app.profile("Show 4K", "show").await;
    app.address("movie", "hd", &[hd]).await;
    app.address("movie", "4k", &[uhd]).await;
    app.address("show", "hd", &[show_hd]).await;
    app.address("show", "4k", &[show_uhd]).await;
    let (folder_id, root_path) = movie_folder(&app).await;
    let movie_hd = seed_movie(&app, folder_id, &root_path, 1701, "History HD", &[hd, uhd]).await;
    let movie_uhd = seed_movie(&app, folder_id, &root_path, 1702, "History UHD", &[uhd]).await;
    let stored = db::movies::find(&app.state.db, movie_hd)
        .await
        .unwrap()
        .unwrap();
    let hd_link = stored
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == hd)
        .unwrap()
        .id;
    let unattributed = db::history::record_grabbed(
        &app.state.db,
        movie_hd,
        "{\"releaseTitle\":\"Unattributed\"}".into(),
    )
    .await
    .unwrap();
    let attributed = db::history::record_grabbed(
        &app.state.db,
        movie_hd,
        json!({ "downloadId": 0, "releaseTitle": "HD event", "qualityProfileId": hd }).to_string(),
    )
    .await
    .unwrap();
    db::history::record_grabbed(
        &app.state.db,
        movie_uhd,
        json!({ "releaseTitle": "UHD event", "qualityProfileId": uhd }).to_string(),
    )
    .await
    .unwrap();
    assert!(attributed.data.contains("\"qualityProfileId\""));
    assert!(!unattributed.data.contains("qualityProfileId"));
    // Detach HD from the movie: its rows must not move to the 4K address.
    db::movies::detach_profiles(&app.state.db, movie_hd, &[hd_link], &[])
        .await
        .unwrap();
    let key = app
        .create_key(&["library:read", "queue:read", "library:add"])
        .await;
    let (status, body) = app
        .key_call(
            Method::GET,
            "/radarr/4k/api/v3/history?includeMovie=true",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["movieId"], movie_uhd, "{body}");
    assert_eq!(body["records"][0]["movie"]["id"], movie_uhd, "{body}");
    let (status, body) = app
        .key_call(
            Method::GET,
            "/radarr/hd/api/v3/history?includeMovie=true",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["sourceTitle"], "HD event", "{body}");
    assert!(body["records"][0]["movie"].is_null(), "{body}");

    let (show_folder_id, show_root) = show_folder(&app).await;
    let seeded = seed_show(
        &app,
        show_folder_id,
        &show_root,
        1703,
        "History Show",
        show_hd,
        show_uhd,
    )
    .await;
    let stored_link = db::shows::profiles_of(&app.state.db, seeded.id)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.quality_profile_id == show_hd)
        .unwrap();
    db::history::record_grabbed_show(
        &app.state.db,
        Some(seeded.id),
        Some(seeded.episode_id),
        json!({
            "showProfileId": stored_link.id,
            "episodeIds": [seeded.episode_id],
            "releaseTitle": "Show HD event",
        })
        .to_string(),
    )
    .await
    .unwrap();
    let (status, body) = app
        .key_call(
            Method::GET,
            "/sonarr/hd/api/v3/history?includeSeries=true&includeEpisode=true",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 1, "{body}");
    assert_eq!(body["records"][0]["series"]["id"], seeded.id, "{body}");
    assert_eq!(
        body["records"][0]["episode"]["id"], seeded.episode_id,
        "{body}"
    );
}

#[tokio::test]
async fn named_two_profile_delete_detaches_both_profiles_on_both_apps() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let anime = app.profile("Anime HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    let show_anime = app.profile("Show Anime", "show").await;
    let show_uhd = app.profile("Show 4K", "show").await;
    app.address("movie", "main", &[hd, anime]).await;
    app.address("movie", "4k", &[uhd]).await;
    app.address("show", "main", &[show_hd, show_anime]).await;
    app.address("show", "4k", &[show_uhd]).await;
    let (movie_folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(
        &app,
        movie_folder_id,
        &root_path,
        1801,
        "Two Profile Movie",
        &[hd, anime, uhd],
    )
    .await;
    let (_, hd_path) = give_movie_file(&app, &root_path, movie_id, hd, "hd.mkv").await;
    let (_, anime_path) = give_movie_file(&app, &root_path, movie_id, anime, "anime.mkv").await;
    let (_, uhd_path) = give_movie_file(&app, &root_path, movie_id, uhd, "uhd.mkv").await;
    let (show_folder_id, show_root) = show_folder(&app).await;
    let show_id = shows::ActiveModel {
        tvdb_id: Set(Some(1802)),
        tmdb_id: Set(Some(1802)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Two Profile Show".into()),
        sort_title: Set("two profile show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("Two Profile Show".into()),
        monitored: Set(true),
        root_folder_id: Set(show_folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for (profile, primary) in [(show_hd, true), (show_anime, false), (show_uhd, false)] {
        show_profiles::ActiveModel {
            show_id: Set(show_id.id),
            quality_profile_id: Set(profile),
            is_primary: Set(primary),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    seasons::ActiveModel {
        show_id: Set(show_id.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episode = episodes::ActiveModel {
        show_id: Set(show_id.id),
        season_number: Set(1),
        episode_number: Set(1),
        title: Set("Pilot".into()),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let links = db::shows::profiles_of(&app.state.db, show_id.id)
        .await
        .unwrap();
    let mut paths = Vec::new();
    for (link, name) in links.iter().zip(["hd.mkv", "anime.mkv", "uhd.mkv"]) {
        let rel = format!("Season 01/{name}");
        let path = format!("{show_root}/Two Profile Show/{rel}");
        std::fs::create_dir_all(format!("{show_root}/Two Profile Show/Season 01")).unwrap();
        std::fs::write(&path, b"video").unwrap();
        let file = episode_files::ActiveModel {
            show_id: Set(show_id.id),
            relative_path: Set(rel),
            size: Set(10),
            quality_id: Set(3),
            show_profile_id: Set(Some(link.id)),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file.id),
            episode_id: Set(episode.id),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
        paths.push(path);
    }
    let key = app
        .create_key(&["library:read", "library:delete", "profiles:read"])
        .await;
    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/radarr/main/api/v3/movie/{movie_id}?deleteFiles=true"),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!std::path::Path::new(&hd_path).exists());
    assert!(!std::path::Path::new(&anime_path).exists());
    assert!(std::path::Path::new(&uhd_path).exists());
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.profiles.len(), 1);
    assert_eq!(stored.profiles[0].quality_profile_id, uhd);

    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/sonarr/main/api/v3/series/{}?deleteFiles=true", show_id.id),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(!std::path::Path::new(&paths[0]).exists());
    assert!(!std::path::Path::new(&paths[1]).exists());
    assert!(std::path::Path::new(&paths[2]).exists());
    let remaining = db::shows::profiles_of(&app.state.db, show_id.id)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].quality_profile_id, show_uhd);
    let _ = episode;
}

#[tokio::test]
async fn named_search_commands_and_search_on_add_cover_the_address_profiles() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let uhd = app.profile("4K", "movie").await;
    let show_hd = app.profile("Show HD", "show").await;
    let show_uhd = app.profile("Show 4K", "show").await;
    app.address("movie", "hd", &[hd]).await;
    app.address("movie", "4k", &[uhd]).await;
    app.address("show", "hd", &[show_hd]).await;
    app.address("show", "4k", &[show_uhd]).await;
    let (folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(
        &app,
        folder_id,
        &root_path,
        1901,
        "Search Movie",
        &[hd, uhd],
    )
    .await;
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let mut movie: db::entities::movies::ActiveModel = stored.model.into();
    movie.digital_release = Set(Some("2020-01-01".into()));
    movie.update(&app.state.db).await.unwrap();
    let search_server = MockServer::start().await;
    mount_movie_indexer(&search_server).await;
    add_movie_indexer(&app, &search_server).await;
    let key = app
        .create_key(&[
            "library:read",
            "library:add",
            "library:edit",
            "search:run",
            "profiles:read",
        ])
        .await;
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/hd/api/v3/command",
            &key,
            Some(json!({ "name": "MoviesSearch", "movieIds": [movie_id] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let deadline = Instant::now() + Duration::from_secs(3);
    while movie_indexer_requests(&search_server).await == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for MoviesSearch indexer request"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let requests = movie_indexer_requests(&search_server).await;
    assert_eq!(
        requests, 1,
        "named address searched profiles outside the address"
    );
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        stored
            .profiles
            .iter()
            .any(|link| link.quality_profile_id == uhd)
    );

    // Search on add of a movie attached through the named address.
    let attach_id = seed_movie(&app, folder_id, &root_path, 1904, "Attach Search", &[hd]).await;
    let stored = db::movies::find(&app.state.db, attach_id)
        .await
        .unwrap()
        .unwrap();
    let mut attach_movie: db::entities::movies::ActiveModel = stored.model.into();
    attach_movie.digital_release = Set(Some("2020-01-01".into()));
    attach_movie.update(&app.state.db).await.unwrap();
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/4k/api/v3/movie",
            &key,
            Some(json!({
                "tmdbId": 1904,
                "qualityProfileId": uhd,
                "rootFolderPath": root_path,
                "monitored": true,
                "addOptions": { "searchForMovie": true },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let deadline = Instant::now() + Duration::from_secs(3);
    while movie_indexer_requests(&search_server).await < 2 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for movie search-on-add"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(movie_indexer_requests(&search_server).await, 2);

    let show_extra = app.profile("Show Extra", "show").await;
    let (show_folder_id, show_root) = show_folder(&app).await;
    let seeded = seed_show(
        &app,
        show_folder_id,
        &show_root,
        1902,
        "Search Show",
        show_uhd,
        show_extra,
    )
    .await;
    let after = json!({
        "tvdbId": 1902,
        "qualityProfileId": show_hd,
        "rootFolderPath": show_root,
        "monitored": true,
        "addOptions": { "searchForMissingEpisodes": true },
    });
    let (status, body) = app
        .key_call(Method::POST, "/sonarr/hd/api/v3/series", &key, Some(after))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let links = db::shows::profiles_of(&app.state.db, seeded.id)
        .await
        .unwrap();
    let hd_link = links
        .iter()
        .find(|l| l.quality_profile_id == show_hd)
        .unwrap()
        .id;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let times = db::shows::profile_episode_search_times(&app.state.db, &[hd_link])
            .await
            .unwrap();
        if times.contains_key(&(hd_link, seeded.episode_id)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for show search-on-add"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let show_extra2 = app.profile("Show Extra Two", "show").await;
    let missing_path = app.media.path().join("tv-missing");
    std::fs::create_dir_all(&missing_path).unwrap();
    let missing_root = missing_path.to_string_lossy().into_owned();
    let missing_folder_id =
        db::root_folders::create_for_kind(&app.state.db, missing_root.clone(), db::profiles::SHOW)
            .await
            .unwrap()
            .id;
    let missing = seed_show(
        &app,
        missing_folder_id,
        &missing_root,
        1903,
        "Missing Search Show",
        show_uhd,
        show_extra2,
    )
    .await;
    let add_missing = json!({
        "tvdbId": 1903,
        "qualityProfileId": show_hd,
        "rootFolderPath": missing_root,
        "monitored": true,
        "addOptions": { "searchForMissingEpisodes": false },
    });
    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/hd/api/v3/series",
            &key,
            Some(add_missing),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let missing_links = db::shows::profiles_of(&app.state.db, missing.id)
        .await
        .unwrap();
    let missing_hd = missing_links
        .iter()
        .find(|l| l.quality_profile_id == show_hd)
        .unwrap()
        .id;
    // Give the two existing episode files to another profile so the address
    // has no file for the episode.
    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/hd/api/v3/command",
            &key,
            Some(json!({ "name": "MissingEpisodeSearch", "seriesId": missing.id })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let times = db::shows::profile_episode_search_times(&app.state.db, &[missing_hd])
            .await
            .unwrap();
        if times.contains_key(&(missing_hd, missing.episode_id)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for MissingEpisodeSearch"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn named_sonarr_episode_views_and_missing_use_all_address_profiles() {
    let app = App::new().await;
    let hd = app.profile("HD", "show").await;
    let anime = app.profile("Anime HD", "show").await;
    let uhd = app.profile("4K", "show").await;
    app.address("show", "main", &[hd, anime]).await;
    app.address("show", "4k", &[uhd]).await;
    let (folder_id, root_path) = show_folder(&app).await;
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(2001)),
        tmdb_id: Set(Some(2001)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Multi Profile Show".into()),
        sort_title: Set("multi profile show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("Multi Profile Show".into()),
        monitored: Set(true),
        root_folder_id: Set(folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let hd_link = show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(hd),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let anime_link = show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(anime),
        is_primary: Set(false),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let outside_link = show_profiles::ActiveModel {
        show_id: Set(show.id),
        quality_profile_id: Set(uhd),
        is_primary: Set(false),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let _ = outside_link;
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let mut episode_ids = Vec::new();
    for number in 1..=2 {
        let episode = episodes::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            episode_number: Set(number),
            title: Set(format!("Episode {number}")),
            air_date_utc: Set(Some("2026-01-02T12:00:00Z".into())),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
        episode_ids.push(episode.id);
    }
    std::fs::create_dir_all(format!("{root_path}/Multi Profile Show/Season 01")).unwrap();
    let mut file_ids = Vec::new();
    for (index, (name, link, episode_id)) in [
        ("anime.mkv", &anime_link, episode_ids[0]),
        ("hd.mkv", &hd_link, episode_ids[1]),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(
            format!("{root_path}/Multi Profile Show/Season 01/{name}"),
            b"video",
        )
        .unwrap();
        let file = episode_files::ActiveModel {
            show_id: Set(show.id),
            relative_path: Set(format!("Season 01/{name}")),
            size: Set(1_000 + index as i64),
            quality_id: Set(3),
            show_profile_id: Set(Some(link.id)),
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
        file_ids.push(file.id);
    }
    let key = app
        .create_key(&["library:read", "search:run", "profiles:read"])
        .await;
    let (status, body) = app
        .key_call(
            Method::GET,
            &format!(
                "/sonarr/main/api/v3/episode?seriesId={}&includeEpisodeFile=true",
                show.id
            ),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{body}");
    let first = rows.iter().find(|row| row["id"] == episode_ids[0]).unwrap();
    let second = rows.iter().find(|row| row["id"] == episode_ids[1]).unwrap();
    assert_eq!(first["episodeFile"]["id"], file_ids[0], "{body}");
    assert_eq!(second["episodeFile"]["id"], file_ids[1], "{body}");
    assert_eq!(rows[0]["seriesId"], show.id, "{body}");

    let (status, body) = app
        .key_call(
            Method::GET,
            "/sonarr/main/api/v3/wanted/missing",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalRecords"], 0, "{body}");

    let (status, body) = app
        .key_call(
            Method::GET,
            "/sonarr/main/api/v3/calendar?start=2026-01-01&end=2026-01-03&includeEpisodeFile=true",
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calendar = body.as_array().unwrap();
    assert_eq!(calendar.len(), 2, "{body}");
    assert!(
        calendar.iter().all(|item| !item["episodeFile"].is_null()),
        "{body}"
    );

    let (status, body) = app
        .key_call(
            Method::POST,
            "/sonarr/main/api/v3/command",
            &key,
            Some(json!({ "name": "MissingEpisodeSearch", "seriesId": show.id })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let times =
        db::shows::profile_episode_search_times(&app.state.db, &[hd_link.id, anime_link.id])
            .await
            .unwrap();
    assert!(
        times.is_empty(),
        "missing search searched an episode with an address file: {times:?}"
    );
}

#[tokio::test]
async fn named_radarr_quality_profile_create_is_refused() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    app.address("movie", "hd", &[hd]).await;
    let key = app
        .create_key(&["profiles:read", "profiles:manage", "library:read"])
        .await;
    let (status, body) = app
        .key_call(
            Method::POST,
            "/radarr/hd/api/v3/qualityprofile",
            &key,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("unnamed")),
        "{body}"
    );
}

#[tokio::test]
async fn named_partial_delete_preflights_every_file_before_removing_any() {
    let app = App::new().await;
    let hd = app.profile("HD", "movie").await;
    let anime = app.profile("Anime HD", "movie").await;
    let extra = app.profile("Extra", "movie").await;
    app.address("movie", "main", &[hd, anime]).await;
    let (folder_id, root_path) = movie_folder(&app).await;
    let movie_id = seed_movie(
        &app,
        folder_id,
        &root_path,
        2001,
        "Preflight Movie",
        &[hd, anime, extra],
    )
    .await;
    let (_, hd_path) = give_movie_file(&app, &root_path, movie_id, hd, "hd.mkv").await;
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let anime_link = stored
        .profiles
        .iter()
        .find(|link| link.quality_profile_id == anime)
        .unwrap();
    let outside = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set("../escape.mkv".into()),
        size: Set(10),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::movies::set_managed_file(&app.state.db, anime_link.id, Some(outside.id))
        .await
        .unwrap();
    let key = app
        .create_key(&["library:read", "library:delete", "profiles:read"])
        .await;
    let (status, body) = app
        .key_call(
            Method::DELETE,
            &format!("/radarr/main/api/v3/movie/{movie_id}?deleteFiles=true"),
            &key,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        std::path::Path::new(&hd_path).exists(),
        "the other file was removed"
    );
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 2, "file rows changed: {files:?}");
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.profiles.len(), 3);
}
