//! Integration tests for `GET /api/v1/history` (issue #357).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{
    libraries, quality_profiles, role_permissions, roles, root_folders, user_role_libraries,
    user_roles,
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

    async fn sign_up(&self, email: &str) -> (String, String) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let (status, cookie, reply) = self
            .send(Method::POST, "/api/auth/sign-up/email", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let user_id = reply["user"]["id"].as_str().unwrap().to_owned();
        (user_id, cookie.unwrap())
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        let (user_id, cookie) = self.sign_up(email).await;
        self.grant_role(email, &user_id, permissions, None).await;
        cookie
    }

    async fn scoped_member(&self, email: &str, permission: &str, library_id: i32) -> String {
        let (user_id, cookie) = self.sign_up(email).await;
        self.grant_role(email, &user_id, &[permission], Some(library_id))
            .await;
        cookie
    }

    async fn grant_role(
        &self,
        email: &str,
        user_id: &str,
        permissions: &[&str],
        library_id: Option<i32>,
    ) {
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
            user_id: Set(user_id.to_owned()),
            role_id: Set(role.id),
            all_libraries: Set(library_id.is_none()),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        if let Some(library_id) = library_id {
            user_role_libraries::ActiveModel {
                user_id: Set(user_id.to_owned()),
                role_id: Set(role.id),
                library_id: Set(library_id),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
    }

    async fn seed_movie(&self, tmdb_id: i32, path: &str, title: &str) -> (i32, i32) {
        let (movie_id, folder_id, _) = self.create_movie(tmdb_id, path, title, None).await;
        (movie_id, folder_id)
    }

    async fn create_movie(
        &self,
        tmdb_id: i32,
        path: &str,
        title: &str,
        library_id: Option<i32>,
    ) -> (i32, i32, i32) {
        let mut folder = root_folders::ActiveModel {
            path: Set(path.into()),
            created_at: Set(db::now()),
            ..Default::default()
        };
        if let Some(library_id) = library_id {
            folder.library_id = Set(library_id);
        }
        let folder = folder.insert(&self.state.db).await.unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::create(
            &self.state.db,
            NewMovie {
                metadata: Metadata {
                    tmdb_id,
                    imdb_id: None,
                    title: title.into(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_lowercase(),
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
                folder_name: format!("{title} (1999)"),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        (movie.model.id, folder.id, profile.id)
    }
}

#[tokio::test]
async fn history_enforces_queue_read_and_validates_paging() {
    let app = App::new().await;
    let no_perms = app.member("none@example.com", &[]).await;
    let reader = app.member("reader@example.com", &["queue:read"]).await;

    let (status, _, _) = app.send(Method::GET, "/api/v1/history", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = app
        .send(Method::GET, "/api/v1/history", Some(&no_perms), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["requiredPermission"], "queue:read");

    let (status, _, body) = app
        .send(Method::GET, "/api/v1/history", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["total"], 0);
    assert_eq!(body["page"], 1);
    assert_eq!(body["pageSize"], 50);

    for uri in [
        "/api/v1/history?page=0",
        "/api/v1/history?pageSize=0",
        "/api/v1/history?pageSize=501",
    ] {
        let (status, _, body) = app.send(Method::GET, uri, Some(&reader), None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], "validation", "{uri}: {body}");
    }
}

#[tokio::test]
async fn history_lists_newest_first_filtered_by_movie_and_event() {
    let app = App::new().await;
    let (first, _) = app.seed_movie(603, "/movies", "The Matrix").await;
    let (second, _) = app.seed_movie(604, "/movies2", "The Matrix Reloaded").await;

    db::history::record_grabbed(&app.state.db, first, "{\"releaseTitle\":\"A\"}".into())
        .await
        .unwrap();
    db::history::record_imported(&app.state.db, first, "{\"relativePath\":\"m.mkv\"}".into())
        .await
        .unwrap();
    db::history::record_failed(&app.state.db, first, "{\"message\":\"stalled\"}".into())
        .await
        .unwrap();
    db::history::record_blocklisted(&app.state.db, first, "{\"releaseTitle\":\"A\"}".into())
        .await
        .unwrap();
    db::history::record_grabbed(&app.state.db, second, "{\"releaseTitle\":\"B\"}".into())
        .await
        .unwrap();

    let (status, body) = app.owner(Method::GET, "/api/v1/history", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    let events: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        events,
        ["grabbed", "blocklisted", "failed", "imported", "grabbed"]
    );
    assert_eq!(body["items"][0]["movieTitle"], "The Matrix Reloaded");

    let (status, body) = app
        .owner(Method::GET, "/api/v1/history?page=2&pageSize=2", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    let events: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["failed", "imported"]);

    let (status, body) = app
        .owner(
            Method::GET,
            &format!("/api/v1/history?movieId={first}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 4);

    let (status, body) = app
        .owner(Method::GET, "/api/v1/history?event=failed", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["data"]["message"], "stalled");
    assert_eq!(body["items"][0]["movieId"], first);

    let (status, body) = app
        .owner(
            Method::GET,
            &format!("/api/v1/history?movieId={first}&event=grabbed"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["movieTitle"], "The Matrix");
    assert_eq!(body["items"][0]["movieYear"], 1999);
}

#[tokio::test]
async fn history_is_scoped_to_the_callers_libraries() {
    let app = App::new().await;
    let default_library = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let kids = libraries::ActiveModel {
        name: Set("Kids".into()),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let (adult, _, _) = app
        .create_movie(603, "/adult", "Adult Movie", Some(default_library))
        .await;
    let (kids_movie, _, _) = app
        .create_movie(604, "/kids", "Kids Movie", Some(kids.id))
        .await;
    db::history::record_grabbed(&app.state.db, adult, "{}".into())
        .await
        .unwrap();
    db::history::record_grabbed(&app.state.db, kids_movie, "{}".into())
        .await
        .unwrap();

    let scoped = app
        .scoped_member("kid@example.com", "queue:read", kids.id)
        .await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/history", Some(&scoped), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["movieId"], kids_movie);

    let (status, _, body) = app
        .send(
            Method::GET,
            &format!("/api/v1/history?movieId={adult}"),
            Some(&scoped),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
}

#[tokio::test]
async fn removing_a_queue_item_with_blocklist_writes_history() {
    let app = App::new().await;
    let (movie_id, _) = app.seed_movie(603, "/movies", "The Matrix").await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-history".into(),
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
                "/api/v1/queue/{}?removeFromClient=false&blocklist=true",
                download.id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, body) = app
        .owner(Method::GET, "/api/v1/history?event=blocklisted", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["movieId"], movie_id);
    assert_eq!(
        body["items"][0]["data"]["releaseTitle"],
        "The.Matrix.1999.1080p.BluRay"
    );
}

#[tokio::test]
async fn a_failed_import_writes_a_failed_history_row() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _, profile_id) = app
        .create_movie(
            900_603,
            &library.path().to_string_lossy(),
            "The Matrix",
            None,
        )
        .await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import-history".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    // The source path does not exist yet, so the import fails and stays
    // retryable (`importFailed`, not blocklisted).
    let source = library.path().join("The.Matrix.1999.1080p.mkv");
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));

    let (status, body) = app
        .owner(Method::GET, "/api/v1/history?event=failed", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["movieId"], movie_id);
    assert_eq!(
        body["items"][0]["data"]["releaseTitle"],
        "The.Matrix.1999.1080p.BluRay"
    );
}

#[tokio::test]
async fn a_failed_import_still_publishes_state_when_history_write_fails() {
    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let (movie_id, _, profile_id) = app
        .create_movie(
            900_603,
            &library.path().to_string_lossy(),
            "The Matrix",
            None,
        )
        .await;
    let download = db::downloads::create(
        &app.state.db,
        NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "failed-import-without-history".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    let source = library.path().join("The.Matrix.1999.1080p.mkv");
    db::downloads::set_content_path(&app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    app.state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_history_insert BEFORE INSERT ON history \
             BEGIN SELECT RAISE(ABORT, 'history write failed'); END",
        )
        .await
        .unwrap();
    let mut rx = app.state.events.subscribe();

    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!((summary.imported, summary.failed), (0, 1));
    let stored = db::downloads::find(&app.state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");

    let mut states = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if event.kind == "download.state" {
            states.push(event.data);
        }
    }
    assert!(
        states
            .iter()
            .any(|state| state["id"] == download.id && state["newState"] == "importFailed"),
        "expected an importFailed download.state event, got {states:?}"
    );
}
