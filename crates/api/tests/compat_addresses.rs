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
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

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
