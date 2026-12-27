//! Manual folder imports and matching failed TV imports (issue #686).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::downloads::NewShowDownload;
use db::entities::{
    episode_file_episodes, episode_files, episodes, quality_profiles, role_permissions, roles,
    root_folders, seasons, shows, user_role_libraries, user_roles,
};
use db::movies::{Metadata, NewMovie};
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
        self.member_with_libraries(email, permissions, None).await
    }

    async fn member_in_library(
        &self,
        email: &str,
        permissions: &[&str],
        library_id: i32,
    ) -> String {
        self.member_with_libraries(email, permissions, Some(library_id))
            .await
    }

    async fn member_with_libraries(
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
}

async fn seed_show(state: &AppState, root_path: &str) -> (i32, Vec<i32>) {
    let folder = root_folders::ActiveModel {
        path: Set(root_path.to_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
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
    .insert(&state.db)
    .await
    .unwrap();
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&state.db)
    .await
    .unwrap();
    let mut episode_ids = Vec::new();
    for number in [1, 2, 3] {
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
        .insert(&state.db)
        .await
        .unwrap();
        episode_ids.push(episode.id);
    }
    (show.id, episode_ids)
}

async fn attach_show_profile(state: &AppState, show_id: i32) -> i32 {
    let any = db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .expect("the seeded Any show profile");
    db::shows::add_profile(&state.db, show_id, any.id)
        .await
        .unwrap();
    db::shows::profiles_of(&state.db, show_id)
        .await
        .unwrap()
        .first()
        .unwrap()
        .id
}

async fn seed_movie(state: &AppState, root_path: &str) -> (i32, i32, i32) {
    let folder = root_folders::ActiveModel {
        path: Set(root_path.to_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let profile = quality_profiles::Entity::find()
        .one(&state.db)
        .await
        .unwrap()
        .unwrap();
    let movie = db::movies::create(
        &state.db,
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
    .unwrap();
    (movie.model.id, movie.profiles[0].id, folder.id)
}

fn write(path: &std::path::Path, bytes: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
async fn failed_tv_import_is_finished_by_mapping_show_and_episodes() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let root = library.path().join("tv");
    std::fs::create_dir_all(&root).unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &root.to_string_lossy()).await;
    let show_profile_id = attach_show_profile(&app.state, show_id).await;
    let source_dir = tempfile::tempdir().unwrap();
    write(&source_dir.path().join("first.mkv"), "first bytes");
    write(&source_dir.path().join("second.mkv"), "second bytes");
    let download = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id,
            show_profile_id: Some(show_profile_id),
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-tv-match".into(),
            release_title: "unparseable.release.name".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 11,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &app.state.db,
        download.id,
        &source_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let (status, files) = app
        .owner(
            Method::GET,
            &format!("/api/v1/queue/{}/files", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let listed = files["files"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{files}");
    assert_eq!(listed[0]["path"], "first.mkv");
    assert_eq!(listed[1]["path"], "second.mkv");
    assert_eq!(files["showId"], show_id);

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/match", download.id),
            Some(json!({
                "showId": show_id,
                "files": [
                    { "path": "first.mkv", "episodeIds": [episode_ids[0]] },
                    { "path": "second.mkv", "episodeIds": [episode_ids[1]] },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "imported", "{reply}");

    let stored = db::shows::episodes_of_download(&app.state.db, download.id)
        .await
        .unwrap();
    assert_eq!(
        stored.iter().map(|episode| episode.id).collect::<Vec<_>>(),
        vec![episode_ids[0], episode_ids[1]]
    );
    let files = db::shows::files_of(&app.state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.iter().all(|file| file.quality_id == 7));
    for (episode_id, name) in [
        (episode_ids[0], "first.mkv"),
        (episode_ids[1], "second.mkv"),
    ] {
        let covering = db::shows::files_of_episode(&app.state.db, episode_id)
            .await
            .unwrap();
        assert_eq!(covering.len(), 1);
        assert!(covering[0].relative_path.ends_with(name));
        let target = root.join("Example Show").join("Season 1").join(name);
        assert!(target.exists(), "{}", target.display());
    }
    // The source stays where it was.
    assert!(source_dir.path().join("first.mkv").exists());
    let (status, queue) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queue, json!([]));
    let download_row = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(download_row.state, "imported");
    assert!(download_row.import_plan.is_none());
}

#[tokio::test]
async fn failed_tv_match_requires_queue_manage_and_refuses_nested_paths() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let root = library.path().join("tv");
    std::fs::create_dir_all(&root).unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &root.to_string_lossy()).await;
    let show_profile_id = attach_show_profile(&app.state, show_id).await;
    let source = tempfile::tempdir().unwrap();
    write(&source.path().join("inside.mkv"), "inside");
    let outside = tempfile::tempdir().unwrap();
    write(&outside.path().join("outside.mkv"), "outside");
    let download = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id,
            show_profile_id: Some(show_profile_id),
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-tv-paths".into(),
            release_title: "unparseable.release.name".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 7,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.path().to_string_lossy())
        .await
        .unwrap();

    let reader = app.member("reader@example.com", &["queue:read"]).await;
    let (status, _, body) = app
        .send(
            Method::GET,
            &format!("/api/v1/queue/{}/files", download.id),
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:manage");

    for path in [
        "../outside.mkv",
        outside
            .path()
            .join("outside.mkv")
            .to_string_lossy()
            .as_ref(),
    ] {
        let (status, reply) = app
            .owner(
                Method::POST,
                &format!("/api/v1/queue/{}/match", download.id),
                Some(json!({
                    "showId": show_id,
                    "files": [{ "path": path, "episodeIds": [episode_ids[0]] }],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {reply}");
    }
    let still = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still.state, "importFailed");

    #[cfg(unix)]
    {
        let link = source.path().join("escape.mkv");
        std::os::unix::fs::symlink(outside.path().join("outside.mkv"), &link).unwrap();
        let (status, reply) = app
            .owner(
                Method::POST,
                &format!("/api/v1/queue/{}/match", download.id),
                Some(json!({
                    "showId": show_id,
                    "files": [{ "path": "escape.mkv", "episodeIds": [episode_ids[0]] }],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    }
}

#[tokio::test]
async fn manual_folder_scan_refuses_paths_outside_allowed_folders() {
    let app = App::new().await;
    let allowed = tempfile::tempdir().unwrap();
    let incoming = allowed.path().join("incoming");
    write(&incoming.join("Some.Movie.2020.1080p.WEB-DL.mkv"), "video");
    let outside = tempfile::tempdir().unwrap();
    write(&outside.path().join("Outside.mkv"), "outside");
    seed_movie(&app.state, &allowed.path().to_string_lossy()).await;

    let (status, body) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(json!({ "path": outside.path().to_string_lossy() })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation");

    let traversal = format!(
        "{}/../{}",
        allowed.path().display(),
        outside.path().file_name().unwrap().to_string_lossy()
    );
    let (status, body) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(json!({ "path": traversal })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let (status, body) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(json!({ "path": incoming.to_string_lossy(), "mediaKind": "movie" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let files = body["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{body}");
    assert_eq!(files[0]["path"], "Some.Movie.2020.1080p.WEB-DL.mkv");
    assert_eq!(files[0]["qualityId"], 3);

    #[cfg(unix)]
    {
        let link = incoming.join("link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let (status, body) = app
            .owner(
                Method::POST,
                "/api/v1/import/manual/scan",
                Some(json!({ "path": link.to_string_lossy() })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[tokio::test]
async fn manual_folder_import_imports_a_movie_and_applies_quality_checks() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _movie_profile_id, _root_id) =
        seed_movie(&app.state, &library.path().to_string_lossy()).await;
    let incoming = library.path().join("incoming");
    let source = incoming.join("Incoming.Movie.2020.1080p.BluRay.mkv");
    write(&source, "better video");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [{
                    "path": "Incoming.Movie.2020.1080p.BluRay.mkv",
                    "targetKind": "movie",
                    "movieId": movie_id,
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(reply["imported"].as_array().unwrap().len(), 1, "{reply}");
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].quality_id, 7);
    assert!(
        library
            .path()
            .join("The Matrix (1999)")
            .join(&files[0].relative_path)
            .exists()
    );
    assert!(source.exists(), "the source file is left in place");

    // A lower quality file is refused instead of replacing the 1080p one.
    let lower = incoming.join("Lower.Movie.2020.720p.mkv");
    write(&lower, "worse video");
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [{
                    "path": "Lower.Movie.2020.720p.mkv",
                    "targetKind": "movie",
                    "movieId": movie_id,
                    "qualityId": 4,
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation");
    assert!(
        reply["detail"].as_str().unwrap().contains("lower than"),
        "{reply}"
    );
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].quality_id, 7);
}

#[tokio::test]
async fn manual_folder_import_maps_tv_episodes_and_refuses_an_overwrite() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &library.path().to_string_lossy()).await;
    attach_show_profile(&app.state, show_id).await;
    let incoming = library.path().join("incoming");
    write(&incoming.join("first.mkv"), "one");
    write(&incoming.join("second.mkv"), "two");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [
                    {
                        "path": "first.mkv",
                        "targetKind": "show",
                        "showId": show_id,
                        "episodeIds": [episode_ids[0]],
                    },
                    {
                        "path": "second.mkv",
                        "targetKind": "show",
                        "showId": show_id,
                        "episodeIds": [episode_ids[1]],
                    },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(reply["imported"].as_array().unwrap().len(), 2, "{reply}");
    let target = library
        .path()
        .join("Example Show")
        .join("Season 1")
        .join("first.mkv");
    assert!(target.exists(), "{}", target.display());

    // A second file for another episode that lands on the same target name
    // fails the overwrite check and leaves the recorded file untouched.
    let other = library.path().join("other");
    write(&other.join("first.mkv"), "clash");
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": other.to_string_lossy(),
                "files": [{
                    "path": "first.mkv",
                    "targetKind": "show",
                    "showId": show_id,
                    "episodeIds": [episode_ids[2]],
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let failed = reply["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{reply}");
    assert!(
        failed[0]["message"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{reply}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"one");
    let covering = db::shows::files_of_episode(&app.state.db, episode_ids[2])
        .await
        .unwrap();
    assert!(covering.is_empty());
}

#[tokio::test]
async fn manual_import_routes_need_import_run() {
    let app = App::new().await;
    let member = app
        .member("queue@example.com", &["queue:manage", "queue:read"])
        .await;
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(json!({ "path": "/tmp" })),
        ),
        (
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({ "path": "/tmp", "files": [] })),
        ),
    ] {
        let (status, _, reply) = app.send(method, path, Some(&member), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
        assert_eq!(reply["requiredPermission"], "import:run");
    }
}

#[tokio::test]
async fn download_client_paths_need_import_run_in_every_library() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let root = library.path().join("movies");
    write(&root.join("incoming/.keep"), "");
    seed_movie(&app.state, &root.to_string_lossy()).await;
    let client_dir = tempfile::tempdir().unwrap();
    write(
        &client_dir
            .path()
            .join("Client.Incoming.2020.1080p.BluRay.mkv"),
        "video",
    );
    db::download_clients::create(
        &app.state.db,
        db::download_clients::Values {
            name: "Local".into(),
            kind: "qbittorrent".into(),
            url: "http://localhost:8080".into(),
            username: None,
            password: None,
            api_key: None,
            category: "unseenarr".into(),
            remote_path: Some("/downloads".into()),
            local_path: Some(client_dir.path().to_string_lossy().into_owned()),
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let default_library = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let scoped = app
        .member_in_library("scoped@example.com", &["import:run"], default_library)
        .await;

    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(&scoped),
            Some(json!({ "path": root.join("incoming").to_string_lossy() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = app
        .send(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(&scoped),
            Some(json!({ "path": client_dir.path().to_string_lossy() })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation");

    let (status, body) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual/scan",
            Some(json!({ "path": client_dir.path().to_string_lossy() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["files"].as_array().unwrap().len(), 1, "{body}");
}

#[tokio::test]
async fn manual_import_rejects_unknown_quality_when_the_profile_does_not_allow_it() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _profile_id, _root_id) =
        seed_movie(&app.state, &library.path().to_string_lossy()).await;
    let stored = db::movies::find(&app.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let profile = quality_profiles::Entity::find_by_id(stored.profiles[0].quality_profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: quality_profiles::ActiveModel = profile.into();
    active.items = Set(json!([
        { "type": "quality", "qualityId": 0, "allowed": false },
        { "type": "quality", "qualityId": 7, "allowed": true }
    ]));
    active.update(&app.state.db).await.unwrap();
    let incoming = library.path().join("incoming");
    write(&incoming.join("No.Quality.mkv"), "video");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [{
                    "path": "No.Quality.mkv",
                    "targetKind": "movie",
                    "movieId": movie_id,
                    "qualityId": 0,
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation", "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("not allowed by the quality profile"),
        "{reply}"
    );
    assert!(
        db::movies::files_of(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn manual_import_refuses_replacing_a_known_quality_file_with_unknown() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &library.path().to_string_lossy()).await;
    let show_profile_id = attach_show_profile(&app.state, show_id).await;
    let folder = library.path().join("Example Show/Season 1");
    write(&folder.join("existing.mkv"), "old video");
    let file = episode_files::ActiveModel {
        show_id: Set(show_id),
        show_profile_id: Set(Some(show_profile_id)),
        relative_path: Set("Season 1/existing.mkv".into()),
        size: Set(9),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(file.id),
        episode_id: Set(episode_ids[0]),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let incoming = library.path().join("incoming");
    write(&incoming.join("replacement.mkv"), "new video");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [{
                    "path": "replacement.mkv",
                    "targetKind": "show",
                    "showId": show_id,
                    "episodeIds": [episode_ids[0]],
                    "qualityId": 0,
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("with Unknown"),
        "{reply}"
    );
    assert_eq!(
        std::fs::read(folder.join("existing.mkv")).unwrap(),
        b"old video"
    );
    assert_eq!(
        db::shows::files_of(&app.state.db, show_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn manual_import_rejects_an_unrecognised_quality_id() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _profile_id, _root_id) =
        seed_movie(&app.state, &library.path().to_string_lossy()).await;
    let incoming = library.path().join("incoming");
    write(&incoming.join("movie.mkv"), "video");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [{
                    "path": "movie.mkv",
                    "targetKind": "movie",
                    "movieId": movie_id,
                    "qualityId": 99999,
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "qualityId", "{reply}");
}

#[tokio::test]
async fn manual_import_refuses_two_files_for_the_same_movie_and_profile() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _profile_id, _root_id) =
        seed_movie(&app.state, &library.path().to_string_lossy()).await;
    let incoming = library.path().join("incoming");
    write(&incoming.join("First.Movie.2020.1080p.BluRay.mkv"), "one");
    write(&incoming.join("Second.Movie.2020.1080p.BluRay.mkv"), "two");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/import/manual",
            Some(json!({
                "path": incoming.to_string_lossy(),
                "files": [
                    {
                        "path": "First.Movie.2020.1080p.BluRay.mkv",
                        "targetKind": "movie",
                        "movieId": movie_id,
                    },
                    {
                        "path": "Second.Movie.2020.1080p.BluRay.mkv",
                        "targetKind": "movie",
                        "movieId": movie_id,
                    },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "files", "{reply}");
    assert!(
        db::movies::files_of(&app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_failed_mapped_show_import_keeps_the_manual_mapping() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let root = library.path().join("tv");
    std::fs::create_dir_all(&root).unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &root.to_string_lossy()).await;
    let show_profile_id = attach_show_profile(&app.state, show_id).await;
    let source = tempfile::tempdir().unwrap();
    write(&source.path().join("first.mkv"), "new bytes");
    // A foreign file at the target path makes the mapped import fail.
    write(
        &root.join("Example Show/Season 1/first.mkv"),
        "already here",
    );
    let download = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id,
            show_profile_id: Some(show_profile_id),
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-tv-mapping-retained".into(),
            release_title: "unparseable.release.name".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 9,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&app.state.db, download.id, &source.path().to_string_lossy())
        .await
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/queue/{}/match", download.id),
            Some(json!({
                "showId": show_id,
                "files": [{ "path": "first.mkv", "episodeIds": [episode_ids[0]] }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "importFailed", "{reply}");

    let stored = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    let plan = stored
        .import_plan
        .expect("the manual mapping stays on the row");
    let manual = plan["manual"].as_array().expect("manual mapping array");
    assert_eq!(manual.len(), 1, "{plan}");
    assert_eq!(manual[0]["episode_ids"], json!([episode_ids[0]]), "{plan}");
    assert!(
        manual[0]["source"].as_str().unwrap().ends_with("first.mkv"),
        "{plan}"
    );
}

#[tokio::test]
async fn queue_source_refuses_a_content_path_outside_the_clients_local_path() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let root = library.path().join("tv");
    std::fs::create_dir_all(&root).unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, &root.to_string_lossy()).await;
    let show_profile_id = attach_show_profile(&app.state, show_id).await;
    let client_dir = tempfile::tempdir().unwrap();
    let client = db::download_clients::create(
        &app.state.db,
        db::download_clients::Values {
            name: "Mapped".into(),
            kind: "qbittorrent".into(),
            url: "http://localhost:8080".into(),
            username: None,
            password: None,
            api_key: None,
            category: "unseenarr".into(),
            remote_path: Some("/downloads".into()),
            local_path: Some(client_dir.path().to_string_lossy().into_owned()),
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(&outside.path().join("outside.mkv"), "video");
    let download = db::downloads::create_for_show(
        &app.state.db,
        NewShowDownload {
            show_id,
            show_profile_id: Some(show_profile_id),
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: Some(client.model.id),
            client_download_id: "outside-local-path".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &app.state.db,
        download.id,
        &outside.path().join("outside.mkv").to_string_lossy(),
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/queue/{}/files", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "path_outside", "{reply}");

    // The same content under the client's local path is listed.
    write(&client_dir.path().join("inside.mkv"), "video");
    db::downloads::set_content_path(
        &app.state.db,
        download.id,
        &client_dir.path().join("inside.mkv").to_string_lossy(),
    )
    .await
    .unwrap();
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/queue/{}/files", download.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["files"].as_array().unwrap().len(), 1, "{reply}");
}
