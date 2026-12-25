use api::scheduler::Scheduler;
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{collections, role_permissions, roles, user_roles};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
    /// `tmdb` is the mock server that stands in for TMDB.
    async fn new(tmdb: &MockServer) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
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

    /// The cookie of a user who holds a new role with `permissions`.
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
}

const MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const COLLECTION: &str = include_str!("../../../fixtures/tmdb/collection_2344.json");

const COLLECTIONS: &str = "/api/v1/collections";
const MOVIES: &str = "/api/v1/movies";
const KEY: &str = "fixture-key-0123456789abcdef";

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

/// An app whose TMDB key is set, with a root folder and a profile.
struct Library {
    app: App,
    root: i64,
    hd: i64,
    _dir: TempDir,
}

async fn library(server: &MockServer) -> Library {
    let app = App::new(server).await;
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (status, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": dir.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let (_, profiles) = app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    let hd = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "HD-1080p")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    Library {
        root: root["id"].as_i64().unwrap(),
        hd,
        app,
        _dir: dir,
    }
}

/// TMDB's answer for another movie of the Matrix collection: the fixture of
/// movie 603 with another id, title, date and status.
fn movie_json(id: i64, title: &str, date: &str, status: &str) -> String {
    let mut movie: Value = serde_json::from_str(MOVIE).unwrap();
    movie["id"] = json!(id);
    movie["title"] = json!(title);
    movie["original_title"] = json!(title);
    movie["release_date"] = json!(date);
    movie["status"] = json!(status);
    movie["external_ids"]["imdb_id"] = json!(format!("tt{id}"));
    movie.to_string()
}

async fn tmdb_movie(server: &MockServer, id: i64, body: String) {
    Mock::given(method("GET"))
        .and(path(format!("/3/movie/{id}")))
        .respond_with(json_body(&body, 200))
        .mount(server)
        .await;
}

/// The collection fixture with a third part that TMDB has not announced,
/// and the three movies.
async fn tmdb_collection(server: &MockServer) {
    tmdb_collection_with(server, &[]).await;
}

/// The collection fixture with every part in `extra` added, and one movie
/// mock per part. A part is `(tmdb id, title, release date)` and is released.
async fn tmdb_collection_with(server: &MockServer, extra: &[(i64, &str, &str)]) {
    let mut collection: Value = serde_json::from_str(COLLECTION).unwrap();
    let parts = collection["parts"].as_array_mut().unwrap();
    parts.push(json!({
        "id": 605,
        "title": "The Matrix Resurrections",
        "original_title": "The Matrix Resurrections",
        "overview": "",
        "poster_path": null,
        "release_date": "2031-01-01",
    }));
    for (id, title, date) in extra {
        parts.push(json!({
            "id": id,
            "title": title,
            "original_title": title,
            "overview": "",
            "poster_path": null,
            "release_date": date,
        }));
    }
    Mock::given(method("GET"))
        .and(path("/3/collection/2344"))
        .respond_with(json_body(&collection.to_string(), 200))
        .mount(server)
        .await;
    tmdb_movie(server, 603, MOVIE.to_owned()).await;
    let reloaded = movie_json(604, "The Matrix Reloaded", "2003-05-15", "Released");
    tmdb_movie(server, 604, reloaded).await;
    let unannounced = movie_json(605, "The Matrix Resurrections", "2031-01-01", "");
    tmdb_movie(server, 605, unannounced).await;
    for (id, title, date) in extra {
        tmdb_movie(server, *id, movie_json(*id, title, date, "Released")).await;
    }
}

/// Waits until the task's last run has a status.
async fn wait_for_task(state: &AppState, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let row = db::tasks::find(&state.db, name).await.unwrap().unwrap();
        match row.last_status.as_deref() {
            Some("ok") => return,
            Some("failed") => panic!("{name} failed: {:?}", row.last_error),
            _ => {}
        }
        assert!(Instant::now() < deadline, "timed out waiting for {name}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn add_movie(lib: &Library, tmdb_id: i64) -> Value {
    let body = json!({
        "tmdbId": tmdb_id, "rootFolderId": lib.root, "qualityProfileIds": [lib.hd],
    });
    let (status, movie) = lib.app.owner(Method::POST, MOVIES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");
    movie
}

#[tokio::test]
async fn adding_movies_of_a_collection_creates_the_collection_once() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let (status, none) = lib.app.owner(Method::GET, COLLECTIONS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none, json!([]));

    let first = add_movie(&lib, 603).await;
    let second = add_movie(&lib, 604).await;

    let (_, listed) = lib.app.owner(Method::GET, COLLECTIONS, None).await;
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let collection = &rows[0];
    assert_eq!(collection["tmdbId"], 2344);
    assert_eq!(collection["title"], "The Matrix Collection");
    assert_eq!(
        collection["overview"],
        "A series of science fiction action films."
    );
    assert_eq!(collection["monitored"], false);
    assert_eq!(collection["rootFolderId"], Value::Null);
    assert_eq!(collection["minimumAvailability"], "released");
    assert_eq!(collection["movieCount"], 2);
    assert_eq!(first["collectionId"], collection["id"]);
    assert_eq!(second["collectionId"], collection["id"]);
}

#[tokio::test]
async fn the_collection_shows_its_movies_and_the_missing_ones() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);

    let (status, detail) = lib.app.owner(Method::GET, &url, None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["title"], "The Matrix Collection");
    assert_eq!(detail["movieCount"], 1);
    assert_eq!(detail["movies"].as_array().unwrap().len(), 1);
    assert_eq!(detail["movies"][0]["tmdbId"], 603);
    let missing: Vec<i64> = detail["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(missing, [604, 605]);
    assert_eq!(detail["missing"][0]["title"], "The Matrix Reloaded");
    assert_eq!(detail["missing"][0]["year"], 2003);

    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{COLLECTIONS}/999"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_scoped_reader_does_not_see_other_libraries_movies_as_missing() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;

    // A second library ("Kids") with its own root folder.
    let (status, kids_lib) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_lib}");
    let kids_lib_id = kids_lib["id"].as_i64().unwrap();
    let kids_dir = tempfile::tempdir().unwrap();
    let (status, kids_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": kids_dir.path().to_str().unwrap(),
                "libraryId": kids_lib_id,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_root}");

    // 603 lives only in the default library, 604 only in Kids; the
    // collection defaults point at the default library.
    let first = add_movie(&lib, 603).await;
    let collection_id = first["collectionId"].clone();
    let url = format!("{COLLECTIONS}/{collection_id}");
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({ "rootFolderId": lib.root, "qualityProfileId": lib.hd })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let (status, second) = lib
        .app
        .owner(
            Method::POST,
            MOVIES,
            Some(json!({
                "tmdbId": 604,
                "rootFolderId": kids_root["id"],
                "qualityProfileIds": [lib.hd],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");

    // Another collection the Kids scope has no visible movie or folder in.
    let hidden = collections::ActiveModel {
        tmdb_id: Set(9999),
        title: Set("Hidden".into()),
        sort_title: Set("hidden".into()),
        monitored: Set(false),
        root_folder_id: Set(Some(lib.root as i32)),
        quality_profile_id: Set(Some(lib.hd as i32)),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    // A reader and editor scoped to Kids only.
    let (status, role) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/roles",
            Some(json!({
                "name": "Kids access",
                "permissions": ["library:read", "library:edit"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{role}");
    let (status, created) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/users",
            Some(json!({
                "name": "Kid",
                "email": "kid@example.com",
                "password": PASSWORD,
                "roleAssignments": [{ "roleId": role["id"], "libraryIds": [kids_lib_id] }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, cookie, _) = lib
        .app
        .send(
            Method::POST,
            "/api/auth/sign-in/email",
            None,
            Some(json!({ "email": "kid@example.com", "password": PASSWORD })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cookie = cookie.unwrap();

    // The detail shows the Kids movie only. 603 exists in another library,
    // so it is not missing either: only the nowhere-held 605 is missing.
    let (status, _, detail) = lib.app.send(Method::GET, &url, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["movieCount"], 1);
    assert_eq!(detail["movies"].as_array().unwrap().len(), 1);
    assert_eq!(detail["movies"][0]["tmdbId"], 604);
    let missing: Vec<i64> = detail["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(missing, [605]);
    // The defaults point outside the scope and stay hidden.
    assert_eq!(detail["rootFolderId"], Value::Null);
    assert_eq!(detail["qualityProfileId"], Value::Null);

    // The list agrees: visible count, hidden defaults, and the collection
    // with nothing visible is omitted. Its detail and mutation are 404.
    let (status, _, listed) = lib
        .app
        .send(Method::GET, COLLECTIONS, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["id"], collection_id);
    assert_eq!(rows[0]["movieCount"], 1);
    assert_eq!(rows[0]["rootFolderId"], Value::Null);
    assert_eq!(rows[0]["qualityProfileId"], Value::Null);
    let hidden_url = format!("{COLLECTIONS}/{}", hidden.id);
    let (status, _, _) = lib
        .app
        .send(Method::GET, &hidden_url, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = lib
        .app
        .send(
            Method::PATCH,
            &hidden_url,
            Some(&cookie),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The PATCH response of the visible collection hides the defaults and
    // counts the visible movies only, like the list and the detail.
    let (status, _, patched) = lib
        .app
        .send(
            Method::PATCH,
            &url,
            Some(&cookie),
            Some(json!({ "minimumAvailability": "announced" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["movieCount"], 1);
    assert_eq!(patched["rootFolderId"], Value::Null);
    assert_eq!(patched["qualityProfileId"], Value::Null);

    // A deleted default root folder (null) also hides the leftover quality
    // profile default from the scoped caller.
    collections::ActiveModel {
        id: Set(collection_id.as_i64().unwrap() as i32),
        root_folder_id: Set(None),
        quality_profile_id: Set(Some(lib.hd as i32)),
        ..Default::default()
    }
    .update(&lib.app.state.db)
    .await
    .unwrap();
    let (status, _, detail) = lib.app.send(Method::GET, &url, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["rootFolderId"], Value::Null);
    assert_eq!(detail["qualityProfileId"], Value::Null);
}

#[tokio::test]
async fn deleting_the_last_movie_keeps_the_collection() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;

    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, listed) = lib.app.owner(Method::GET, COLLECTIONS, None).await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], movie["collectionId"]);
    assert_eq!(listed[0]["movieCount"], 0);
}

#[tokio::test]
async fn monitoring_adds_the_missing_released_movies_with_the_collection_defaults() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let id = movie["collectionId"].clone();
    let url = format!("{COLLECTIONS}/{id}");
    // Two released movies are missing now: 603 and 604. The third part is
    // not announced and stays out.
    lib.app
        .owner(Method::DELETE, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
                "minimumAvailability": "inCinemas",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["monitored"], true);
    assert_eq!(patched["rootFolderId"], lib.root);
    assert_eq!(patched["qualityProfileId"], lib.hd);
    assert_eq!(patched["minimumAvailability"], "inCinemas");
    assert_eq!(patched["movieCount"], 2);

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let movies = movies.as_array().unwrap();
    assert_eq!(movies.len(), 2);
    for movie in movies {
        assert_eq!(movie["collectionId"], id);
        assert_eq!(movie["monitored"], true);
        assert_eq!(movie["rootFolderId"], lib.root);
        assert_eq!(movie["minimumAvailability"], "inCinemas");
        assert_eq!(movie["profiles"][0]["qualityProfileId"], lib.hd);
        assert_eq!(movie["profiles"][0]["isPrimary"], true);
    }
    let tmdb_ids: Vec<i64> = movies
        .iter()
        .map(|m| m["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(tmdb_ids, [603, 604]);

    // The detail lists only the movie that is still missing.
    let (_, detail) = lib.app.owner(Method::GET, &url, None).await;
    assert_eq!(detail["missing"].as_array().unwrap().len(), 1);
    assert_eq!(detail["missing"][0]["tmdbId"], 605);

    // Monitoring again adds nothing.
    let (status, _) = lib
        .app
        .owner(Method::PATCH, &url, Some(json!({ "monitored": true })))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(movies.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn monitoring_uses_the_movie_folder_template_for_the_added_movies() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    lib.app
        .owner(Method::DELETE, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({
                "movieFolder": "{Movie Collection} - {Movie Title} ({Release Year})"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let mut folders: Vec<&str> = movies
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["folderName"].as_str().unwrap())
        .collect();
    folders.sort_unstable();
    assert_eq!(
        folders,
        [
            "The Matrix Collection - The Matrix (1999)",
            "The Matrix Collection - The Matrix Reloaded (2003)"
        ]
    );
}

#[tokio::test]
async fn refresh_uses_the_movie_folder_template_for_new_movies() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({
                "movieFolder": "{Movie Collection} - {Movie Title} ({Release Year}) {tmdb-{TmdbId}}"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    // TMDB announces a fourth part after the collection was monitored.
    server.reset().await;
    tmdb_collection_with(
        &server,
        &[(606, "The Matrix Resurrections Part Two", "2028-04-01")],
    )
    .await;
    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let added = movies
        .as_array()
        .unwrap()
        .iter()
        .find(|movie| movie["tmdbId"] == 606)
        .expect("the new movie is in the library");
    assert_eq!(
        added["folderName"],
        "The Matrix Collection - The Matrix Resurrections Part Two (2028) {tmdb-606}"
    );
}

#[tokio::test]
async fn collection_defaults_refuse_a_show_root_folder_and_profile() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);

    let show_dir = tempfile::tempdir().unwrap();
    let (status, show_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": show_dir.path().to_str().unwrap(),
                "mediaKind": "show",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show_root}");
    let (_, profiles) = lib
        .app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    let show_profile = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["mediaKind"] == "show")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    for (field, body) in [
        (
            "rootFolderId",
            json!({ "rootFolderId": show_root["id"], "qualityProfileId": lib.hd }),
        ),
        (
            "qualityProfileId",
            json!({ "rootFolderId": lib.root, "qualityProfileId": show_profile }),
        ),
    ] {
        let (status, reply) = lib.app.owner(Method::PATCH, &url, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
    let (_, detail) = lib.app.owner(Method::GET, &url, None).await;
    assert_eq!(detail["rootFolderId"], Value::Null);
    assert_eq!(detail["qualityProfileId"], Value::Null);
}

#[tokio::test]
async fn refresh_refuses_collection_defaults_of_the_other_kind() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let collection_id = movie["collectionId"].as_i64().unwrap() as i32;

    let show_dir = tempfile::tempdir().unwrap();
    let (status, show_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": show_dir.path().to_str().unwrap(),
                "mediaKind": "show",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show_root}");
    let show_root_id = show_root["id"].as_i64().unwrap() as i32;
    let (_, profiles) = lib
        .app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    let show_profile_id = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["mediaKind"] == "show")
        .unwrap()["id"]
        .as_i64()
        .unwrap() as i32;

    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    for (root_folder_id, quality_profile_id, expected) in [
        (
            show_root_id,
            lib.hd as i32,
            "rootFolderId must be the id of a movie root folder",
        ),
        (
            lib.root as i32,
            show_profile_id,
            "qualityProfileId must be ids of existing quality profiles for this kind of media",
        ),
    ] {
        collections::ActiveModel {
            id: Set(collection_id),
            root_folder_id: Set(Some(root_folder_id)),
            quality_profile_id: Set(Some(quality_profile_id)),
            monitored: Set(true),
            ..Default::default()
        }
        .update(&lib.app.state.db)
        .await
        .unwrap();
        scheduler.trigger("metadata.refresh").await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let row = loop {
            let row = db::tasks::find(&lib.app.state.db, "metadata.refresh")
                .await
                .unwrap()
                .unwrap();
            if row
                .last_status
                .as_deref()
                .is_some_and(|status| status != "running")
            {
                break row;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the refresh"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(row.last_status.as_deref(), Some("failed"), "{row:?}");
        let error = row.last_error.unwrap_or_default();
        assert!(error.contains(expected), "{error}");
    }

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(movies.as_array().unwrap().len(), 1, "{movies}");
}

#[tokio::test]
async fn monitoring_needs_a_root_folder_and_a_profile_and_valid_values() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);

    for (field, body) in [
        ("rootFolderId", json!({ "monitored": true })),
        (
            "qualityProfileId",
            json!({ "monitored": true, "rootFolderId": lib.root }),
        ),
        ("rootFolderId", json!({ "rootFolderId": 9999 })),
        ("qualityProfileId", json!({ "qualityProfileId": 9999 })),
        (
            "minimumAvailability",
            json!({ "minimumAvailability": "soon" }),
        ),
    ] {
        let (status, reply) = lib.app.owner(Method::PATCH, &url, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
    let (_, detail) = lib.app.owner(Method::GET, &url, None).await;
    assert_eq!(detail["monitored"], false);

    // Defaults can be set without monitoring; nothing is added.
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({ "rootFolderId": lib.root, "qualityProfileId": lib.hd })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["monitored"], false);
    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(movies.as_array().unwrap().len(), 1);

    let (status, _) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{COLLECTIONS}/999"),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_tmdb_failure_while_monitoring_leaves_the_collection_unchanged() {
    let server = MockServer::start().await;
    tmdb_movie(&server, 603, MOVIE.to_owned()).await;
    Mock::given(method("GET"))
        .and(path("/3/collection/2344"))
        .respond_with(json_body("{}", 500))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);

    let (status, reply) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true, "rootFolderId": lib.root, "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    let (_, listed) = lib.app.owner(Method::GET, COLLECTIONS, None).await;
    assert_eq!(listed[0]["monitored"], false);
    assert_eq!(listed[0]["rootFolderId"], Value::Null);
}

#[tokio::test]
async fn changes_are_audited() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    lib.app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true, "rootFolderId": lib.root, "qualityProfileId": lib.hd,
            })),
        )
        .await;

    let (_, audit) = lib.app.owner(Method::GET, "/api/v1/audit-log", None).await;
    let text = audit.to_string();
    assert!(text.contains("collection.updated"), "{text}");
}

#[tokio::test]
async fn reading_needs_library_read_and_changing_needs_library_edit() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    let reader = lib.app.member("read@example.com", &["library:read"]).await;
    let editor = lib.app.member("edit@example.com", &["library:edit"]).await;
    let adder = lib.app.member("add@example.com", &["library:add"]).await;

    for (cookie, read, edit) in [
        (&reader, StatusCode::OK, StatusCode::FORBIDDEN),
        (&editor, StatusCode::FORBIDDEN, StatusCode::OK),
        (&adder, StatusCode::FORBIDDEN, StatusCode::FORBIDDEN),
    ] {
        for path in [COLLECTIONS, url.as_str()] {
            let (status, _, _) = lib.app.send(Method::GET, path, Some(cookie), None).await;
            assert_eq!(status, read, "GET {path}");
        }
        let patch = json!({ "monitored": false });
        let (status, _, _) = lib
            .app
            .send(Method::PATCH, &url, Some(cookie), Some(patch))
            .await;
        assert_eq!(status, edit, "PATCH");
    }
}

#[tokio::test]
async fn refresh_adds_new_movies_of_a_monitored_collection() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let collection_id = movie["collectionId"].clone();
    let url = format!("{COLLECTIONS}/{collection_id}");
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
                "minimumAvailability": "inCinemas",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    // TMDB announces a fourth part after the collection was monitored.
    server.reset().await;
    tmdb_collection_with(
        &server,
        &[(606, "The Matrix Resurrections Part Two", "2028-04-01")],
    )
    .await;

    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let movies = movies.as_array().unwrap();
    assert_eq!(movies.len(), 3, "{movies:?}");
    let added = movies
        .iter()
        .find(|movie| movie["tmdbId"] == 606)
        .expect("the new movie is in the library");
    assert_eq!(added["collectionId"], collection_id);
    assert_eq!(added["rootFolderId"], lib.root);
    assert_eq!(added["minimumAvailability"], "inCinemas");
    assert_eq!(added["monitored"], true);
    assert_eq!(added["profiles"][0]["qualityProfileId"], lib.hd);

    // The task recorded the addition in the history.
    let (_, audit) = lib.app.owner(Method::GET, "/api/v1/audit-log", None).await;
    let created = audit["items"].as_array().unwrap().iter().find(|entry| {
        entry["action"] == "movie.created"
            && entry["actorName"] == "system"
            && entry["data"]["tmdbId"] == 606
    });
    assert!(created.is_some(), "{audit}");

    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let added_id = added["id"].as_i64().unwrap();
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let event = events
        .iter()
        .find(|event| event.kind == "movie.added" && event.payload["movieId"] == json!(added_id))
        .expect("collection add emitted movie.added");
    assert_eq!(event.payload["tmdbId"], 606);
    assert_eq!(event.payload["title"], "The Matrix Resurrections Part Two");
    assert_eq!(event.payload["year"], 2028);
    assert_eq!(event.payload["rootFolderId"], lib.root);
    assert_eq!(event.payload["collectionId"], collection_id);
    assert_eq!(event.payload["libraryId"], json!(library_id));
    assert_eq!(event.dedupe_key, Some(format!("movie:{added_id}")));
    assert_eq!(event.actor, "system");
}

#[tokio::test]
async fn refresh_of_a_monitored_collection_with_either_default_missing_fails() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let collection_id = movie["collectionId"].as_i64().unwrap() as i32;
    let url = format!("{COLLECTIONS}/{collection_id}");
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    // Deleting either default sets that column null (docs/04-database.md);
    // simulate each foreign-key result independently.
    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    for (root_folder_id, quality_profile_id, expected_error) in [
        (
            None,
            Some(lib.hd as i32),
            "monitored but has no root folder",
        ),
        (
            Some(lib.root as i32),
            None,
            "monitored but has no quality profile",
        ),
    ] {
        collections::ActiveModel {
            id: Set(collection_id),
            root_folder_id: Set(root_folder_id),
            quality_profile_id: Set(quality_profile_id),
            ..Default::default()
        }
        .update(&lib.app.state.db)
        .await
        .unwrap();

        scheduler.trigger("metadata.refresh").await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let row = loop {
            let row = db::tasks::find(&lib.app.state.db, "metadata.refresh")
                .await
                .unwrap()
                .unwrap();
            if row
                .last_status
                .as_deref()
                .is_some_and(|status| status != "running")
            {
                break row;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the refresh"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(row.last_status.as_deref(), Some("failed"), "{row:?}");
        let error = row.last_error.unwrap_or_default();
        assert!(error.contains(expected_error), "{error}");
    }

    // Nothing was added for the collection without defaults.
    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(movies.as_array().unwrap().len(), 2, "{movies}");
}

#[tokio::test]
async fn refresh_does_not_readd_a_movie_deleted_with_an_import_exclusion() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    // Monitoring adds 604 (603 is already there).
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let added = movies
        .as_array()
        .unwrap()
        .iter()
        .find(|movie| movie["tmdbId"] == 604)
        .expect("604 was added by monitoring")
        .clone();

    // Deleting it with an import exclusion keeps the refresh from adding
    // it again.
    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?addImportExclusion=true", added["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let tmdb_ids: Vec<i64> = movies
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(tmdb_ids, [603], "{movies}");

    // Deleting without an exclusion leaves the movie missing again, so the
    // next refresh re-adds it; the excluded 604 stays out.
    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?addImportExclusion=false", movies[0]["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;
    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let tmdb_ids: Vec<i64> = movies
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(tmdb_ids, [603], "{movies}");
}

#[tokio::test]
async fn refresh_keeps_a_movie_that_left_the_tmdb_collection() {
    let server = MockServer::start().await;
    // The collection now lists only 603; 604 was added earlier and left it.
    let mut collection: Value = serde_json::from_str(COLLECTION).unwrap();
    let first_part = collection["parts"][0].clone();
    collection["parts"] = json!([first_part]);
    Mock::given(method("GET"))
        .and(path("/3/collection/2344"))
        .respond_with(json_body(&collection.to_string(), 200))
        .mount(&server)
        .await;
    tmdb_movie(&server, 603, MOVIE.to_owned()).await;
    tmdb_movie(
        &server,
        604,
        movie_json(604, "The Matrix Reloaded", "2003-05-15", "Released"),
    )
    .await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    let url = format!("{COLLECTIONS}/{}", movie["collectionId"]);
    let (status, second) = lib
        .app
        .owner(
            Method::POST,
            MOVIES,
            Some(json!({
                "tmdbId": 604,
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.hd],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &url,
            Some(json!({
                "monitored": true,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.hd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    let tmdb_ids: Vec<i64> = movies
        .as_array()
        .unwrap()
        .iter()
        .map(|movie| movie["tmdbId"].as_i64().unwrap())
        .collect();
    assert_eq!(tmdb_ids, [603, 604], "{movies}");
}

#[tokio::test]
async fn refresh_an_unmonitored_collection_adds_nothing() {
    let server = MockServer::start().await;
    tmdb_collection(&server).await;
    let lib = library(&server).await;
    let movie = add_movie(&lib, 603).await;
    assert!(movie["collectionId"].is_i64());

    let scheduler = Scheduler::new(lib.app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    wait_for_task(&lib.app.state, "metadata.refresh").await;

    let (_, movies) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(movies.as_array().unwrap().len(), 1, "{movies}");
}
