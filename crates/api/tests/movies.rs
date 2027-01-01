use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::entities::{movie_files, movies, role_permissions, roles, user_role_libraries, user_roles};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use wiremock::matchers::{method, path, query_param};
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

    /// A user who holds a new role with `permissions`. Returns the user's
    /// cookie and the role id.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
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
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        (user_id, cookie.unwrap(), role.id)
    }

    /// Attaches a role restricted to some libraries to an existing user.
    async fn add_scoped_role(&self, user_id: &str, permissions: &[&str], library_ids: &[i32]) {
        let role = roles::ActiveModel {
            name: Set(format!("Scoped role of {user_id}")),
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
            all_libraries: Set(false),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for library_id in library_ids {
            user_role_libraries::ActiveModel {
                user_id: Set(user_id.to_owned()),
                role_id: Set(role.id),
                library_id: Set(*library_id),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
    }

    async fn add_indexer(&self, server: &MockServer) {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": "Alpha",
                    "url": server.uri(),
                    "apiKey": "indexer-key",
                    "categories": [2000],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }
}

const MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const NOT_FOUND: &str = include_str!("../../../fixtures/tmdb/error_not_found.json");
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const EMPTY_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel></channel></rss>
"#;

const MOVIES: &str = "/api/v1/movies";
const KEY: &str = "fixture-key-0123456789abcdef";

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn xml_body(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

async fn mount_empty_indexer(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml_body(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml_body(EMPTY_FEED))
        .mount(server)
        .await;
}

async fn search_reached_indexer(server: &MockServer) -> bool {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .any(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=movie"))
        })
}

/// An app whose TMDB key is set, with a real root folder and two profiles.
struct Library {
    app: App,
    root: i64,
    hd: i64,
    uhd: i64,
    dir: TempDir,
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
    let id = |name: &str| {
        profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    Library {
        root: root["id"].as_i64().unwrap(),
        hd: id("HD-1080p"),
        uhd: id("Ultra-HD"),
        app,
        dir,
    }
}

async fn tmdb_movie(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(json_body(MOVIE, 200))
        .mount(server)
        .await;
}

fn add_body(lib: &Library) -> Value {
    json!({ "tmdbId": 603, "rootFolderId": lib.root, "qualityProfileIds": [lib.hd] })
}

async fn add(lib: &Library) -> Value {
    let (status, reply) = lib
        .app
        .owner(Method::POST, MOVIES, Some(add_body(lib)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply
}

#[tokio::test]
async fn adding_a_movie_fetches_metadata_and_names_the_folder_like_radarr() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;

    let movie = add(&lib).await;
    assert_eq!(movie["title"], "The Matrix");
    assert_eq!(movie["sortTitle"], "matrix");
    assert_eq!(movie["year"], 1999);
    assert_eq!(movie["imdbId"], "tt0133093");
    assert_eq!(movie["tmdbId"], 603);
    assert_eq!(movie["folderName"], "The Matrix (1999)");
    assert_eq!(movie["status"], "released");
    assert_eq!(movie["monitored"], true);
    assert_eq!(movie["minimumAvailability"], "released");
    assert_eq!(movie["runtime"], 136);
    assert_eq!(movie["profiles"][0]["qualityProfileId"], lib.hd);
    assert_eq!(movie["profiles"][0]["isPrimary"], true);
    assert_eq!(movie["profiles"][0]["fileId"], Value::Null);
    // Adding creates nothing on disk.
    assert_eq!(std::fs::read_dir(lib.dir.path()).unwrap().count(), 0);

    let (status, listed) = lib.app.owner(Method::GET, MOVIES, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["title"], "The Matrix");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/999"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, me) = lib.app.owner(Method::GET, "/api/v1/me", None).await;
    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let added: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "movie.added")
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].payload["movieId"], movie["id"]);
    assert_eq!(added[0].payload["tmdbId"], 603);
    assert_eq!(added[0].payload["title"], "The Matrix");
    assert_eq!(added[0].payload["year"], 1999);
    assert_eq!(added[0].payload["rootFolderId"], lib.root);
    assert_eq!(added[0].payload["libraryId"], json!(library_id));
    assert_eq!(
        added[0].dedupe_key,
        Some(format!("movie:{}", movie["id"].as_i64().unwrap()))
    );
    assert_eq!(added[0].actor, me["user"]["id"].as_str().unwrap());
}

#[tokio::test]
async fn adding_a_movie_twice_is_a_409_before_tmdb_is_called_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(json_body(MOVIE, 200))
        .expect(1)
        .mount(&server)
        .await;
    let lib = library(&server).await;
    add(&lib).await;

    let (status, reply) = lib
        .app
        .owner(Method::POST, MOVIES, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "movie_exists");
}

#[tokio::test]
async fn adding_takes_several_profiles_tags_and_options() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, tag) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "Kids" })),
        )
        .await;
    assert_eq!(tag["label"], "kids");

    let (status, movie) = lib
        .app
        .owner(
            Method::POST,
            MOVIES,
            Some(json!({
                "tmdbId": 603,
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.uhd, lib.hd],
                "monitored": false,
                "minimumAvailability": "inCinemas",
                "tags": [tag["id"]],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");
    assert_eq!(movie["monitored"], false);
    assert_eq!(movie["minimumAvailability"], "inCinemas");
    assert_eq!(movie["tags"], json!([tag["id"]]));
    assert_eq!(movie["profiles"][0]["qualityProfileId"], lib.uhd);
    assert_eq!(movie["profiles"][0]["isPrimary"], true);
    assert_eq!(movie["profiles"][1]["qualityProfileId"], lib.hd);
    assert_eq!(movie["profiles"][1]["isPrimary"], false);
}

#[tokio::test]
async fn search_on_add_needs_search_run_in_the_movie_library() {
    for (email, scoped_elsewhere) in [
        ("adder@example.com", false),
        ("elsewhere@example.com", true),
    ] {
        let tmdb = MockServer::start().await;
        tmdb_movie(&tmdb).await;
        let lib = library(&tmdb).await;
        let indexer = MockServer::start().await;
        mount_empty_indexer(&indexer).await;
        lib.app.add_indexer(&indexer).await;
        let (user_id, cookie, _) = lib.app.member(email, &["library:add"]).await;
        if scoped_elsewhere {
            // The caller holds `search:run`, but only in another library.
            let (status, other) = lib
                .app
                .owner(
                    Method::POST,
                    "/api/v1/libraries",
                    Some(json!({ "name": "Other" })),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{other}");
            let other_id = other["id"].as_i64().unwrap() as i32;
            lib.app
                .add_scoped_role(&user_id, &["search:run"], &[other_id])
                .await;
        }
        let (status, _, movie) = lib
            .app
            .send(
                Method::POST,
                MOVIES,
                Some(&cookie),
                Some(json!({
                    "tmdbId": 603,
                    "rootFolderId": lib.root,
                    "qualityProfileIds": [lib.hd],
                    "monitored": true,
                    "searchOnAdd": true,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{movie}");
        assert_eq!(movie["monitored"], true);
        // Give a wrongly ungated spawned search time to reach the indexer.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !search_reached_indexer(&indexer).await,
            "a search ran without `search:run` in the movie's library ({email})"
        );
    }

    let tmdb = MockServer::start().await;
    tmdb_movie(&tmdb).await;
    let lib = library(&tmdb).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    let (_, cookie, _) = lib
        .app
        .member("searcher@example.com", &["library:add", "search:run"])
        .await;
    let (status, _, movie) = lib
        .app
        .send(
            Method::POST,
            MOVIES,
            Some(&cookie),
            Some(json!({
                "tmdbId": 603,
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.hd],
                "monitored": true,
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !search_reached_indexer(&indexer).await {
        assert!(
            Instant::now() < deadline,
            "search on add did not reach the indexer"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn search_on_add_is_skipped_while_automation_is_paused() {
    let tmdb = MockServer::start().await;
    tmdb_movie(&tmdb).await;
    let lib = library(&tmdb).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    db::settings::set_bool(&lib.app.state.db, "automation.paused", true)
        .await
        .unwrap();

    let (status, _, movie) = lib
        .app
        .send(
            Method::POST,
            MOVIES,
            Some(&lib.app.owner),
            Some(json!({
                "tmdbId": 603,
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.hd],
                "monitored": true,
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "search on add ran while automation is paused"
    );
    assert_eq!(
        db::settings::get_bool(&lib.app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn add_rejects_bad_input_without_calling_tmdb() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(MOVIE, 200))
        .expect(0)
        .mount(&server)
        .await;
    let lib = library(&server).await;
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
    let show_root_id = show_root["id"].as_i64().unwrap();

    for (field, change) in [
        ("qualityProfileIds", json!({ "qualityProfileIds": [] })),
        ("qualityProfileIds", json!({ "qualityProfileIds": [9999] })),
        ("rootFolderId", json!({ "rootFolderId": 9999 })),
        ("rootFolderId", json!({ "rootFolderId": show_root_id })),
        (
            "minimumAvailability",
            json!({ "minimumAvailability": "soon" }),
        ),
        ("tags", json!({ "tags": [9999] })),
    ] {
        let mut request = add_body(&lib);
        request
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let (status, reply) = lib.app.owner(Method::POST, MOVIES, Some(request)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
}

#[tokio::test]
async fn add_reports_tmdb_problems() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(json_body(NOT_FOUND, 404))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    let (status, reply) = lib
        .app
        .owner(Method::POST, MOVIES, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply["errors"][0]["field"], "tmdbId");
}

#[tokio::test]
async fn patch_changes_monitored_availability_tags_and_the_primary_profile() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let path = format!("{MOVIES}/{}", movie["id"]);
    let (_, tag) = lib
        .app
        .owner(Method::POST, "/api/v1/tags", Some(json!({ "label": "4k" })))
        .await;

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "monitored": false,
                "minimumAvailability": "announced",
                "tags": [tag["id"]],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["monitored"], false);
    assert_eq!(patched["minimumAvailability"], "announced");
    assert_eq!(patched["tags"], json!([tag["id"]]));

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "minimumAvailability": "nope" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{patched}");
    let (status, _) = lib
        .app
        .owner(Method::PATCH, &path, Some(json!({ "tags": [9999] })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = lib
        .app
        .owner(Method::PATCH, &format!("{MOVIES}/999"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_second_profile_can_be_added_and_the_primary_moves_before_it_is_removed() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let id = movie["id"].as_i64().unwrap();
    let path = format!("{MOVIES}/{id}");
    let first = movie["profiles"][0]["id"].as_i64().unwrap();

    // The only profile cannot go.
    let (status, reply) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/profiles/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "last_profile");

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": lib.uhd })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["profiles"].as_array().unwrap().len(), 2);
    let second = reply["profiles"][1]["id"].as_i64().unwrap();
    assert_eq!(reply["profiles"][1]["isPrimary"], false);

    let (status, again) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": lib.uhd })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": 9999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Removing the primary one is refused until another is primary.
    let (status, reply) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/profiles/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "primary_profile");
    let (status, reply) = lib
        .app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "primaryProfileId": second })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["profiles"][0]["id"], second);
    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/profiles/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, reply) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(reply["profiles"].as_array().unwrap().len(), 1);

    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/profiles/9999"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib
        .app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "primaryProfileId": 9999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn detaching_a_movie_profile_with_an_active_download_is_a_409_and_keeps_it() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let id = movie["id"].as_i64().unwrap() as i32;
    let path = format!("{MOVIES}/{id}");
    let (status, with_profile) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": lib.uhd })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{with_profile}");
    let secondary = with_profile["profiles"][1]["id"].as_i64().unwrap() as i32;
    let mut finished = Vec::new();
    for state in ["imported", "failed"] {
        let row = db::downloads::create(
            &lib.app.state.db,
            db::downloads::NewDownload {
                movie_id: id,
                movie_profile_id: Some(secondary),
                indexer_id: None,
                download_client_id: None,
                client_download_id: format!("done-{state}"),
                release_title: format!("The.Matrix.1999.UHD.{state}"),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: state.into(),
            },
        )
        .await
        .unwrap();
        finished.push((row.id, state));
    }
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: id,
            movie_profile_id: Some(secondary),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-hash".into(),
            release_title: "The.Matrix.1999.UHD.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{path}/profiles/{secondary}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "active_downloads");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("The.Matrix.1999.UHD.BluRay"), "{detail}");
    assert!(detail.contains("downloading"), "{detail}");

    // Nothing changed: the profile stays attached, every download stays
    // linked and no audit event is recorded.
    let (status, stored) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(stored["profiles"][1]["id"], secondary);
    for (row_id, _) in finished
        .iter()
        .copied()
        .chain([(download.id, "downloading")])
    {
        let row = db::downloads::find(&lib.app.state.db, row_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.movie_profile_id, Some(secondary));
    }
    let (_, log) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=movie.profile_removed",
            None,
        )
        .await;
    assert_eq!(log["total"], 0, "{log}");

    // Finished downloads do not block the detach and stay as history.
    db::downloads::mark_removed(&lib.app.state.db, download.id, false, "Removed from queue")
        .await
        .unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{path}/profiles/{secondary}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (_, stored) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(stored["profiles"].as_array().unwrap().len(), 1);
    for (row_id, state) in finished.into_iter().chain([(download.id, "removed")]) {
        let row = db::downloads::find(&lib.app.state.db, row_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.movie_profile_id, None);
        assert_eq!(row.state, state);
    }
}

#[tokio::test]
async fn the_primary_profile_route_moves_primary_and_is_idempotent() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let id = movie["id"].as_i64().unwrap();
    let path = format!("{MOVIES}/{id}");
    let first = movie["profiles"][0]["id"].as_i64().unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": lib.uhd })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let second = reply["profiles"][1]["id"].as_i64().unwrap();

    // A profile id that is not attached to this movie is refused, and a
    // missing movie answers 404.
    let (status, _) = lib
        .app
        .owner(Method::POST, &format!("{path}/profiles/9999/primary"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            &format!("{MOVIES}/999/profiles/{second}/primary"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut rx = lib.app.state.events.subscribe();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles/{second}/primary"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["profiles"][0]["id"], second);
    assert_eq!(reply["profiles"][0]["isPrimary"], true);
    assert_eq!(reply["profiles"][1]["id"], first);
    assert_eq!(reply["profiles"][1]["isPrimary"], false);

    // The change records an audit event and publishes movie.updated.
    let event = rx.try_recv().expect("expected movie.updated event");
    assert_eq!(event.kind, "movie.updated");
    assert_eq!(event.data, json!({ "id": id }));
    let (_, log) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=movie.primary_profile_changed",
            None,
        )
        .await;
    assert_eq!(log["total"], 1, "{log}");
    assert_eq!(log["items"][0]["targetKind"], "movie");
    assert_eq!(log["items"][0]["data"]["movieProfileId"], second);
    assert_eq!(log["items"][0]["data"]["previousPrimaryProfileId"], first);

    // Naming the primary profile again leaves the profiles as they are,
    // and records and publishes nothing.
    let (status, again) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles/{second}/primary"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["profiles"], reply["profiles"]);
    assert!(
        matches!(
            rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "repeat call published an event"
    );
    let (_, log) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=movie.primary_profile_changed",
            None,
        )
        .await;
    assert_eq!(log["total"], 1, "{log}");

    // The old primary can now be removed.
    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/profiles/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

async fn seed_movie_in_root(
    db: &db::DatabaseConnection,
    root: i32,
    tmdb_id: i32,
    folder_name: &str,
) -> i32 {
    movies::ActiveModel {
        tmdb_id: Set(tmdb_id),
        title: Set(format!("Seed {tmdb_id}")),
        sort_title: Set(format!("seed {tmdb_id}")),
        year: Set(2020),
        status: Set("released".into()),
        genres: Set(json!([])),
        root_folder_id: Set(root),
        folder_name: Set(folder_name.into()),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

/// The movie folder with one file, written to disk and recorded.
async fn with_file(lib: &Library, movie: &Value, name: &str, managed: bool) -> (i64, PathBuf) {
    let folder = lib.dir.path().join(movie["folderName"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(name), b"video").unwrap();
    let profile = managed.then(|| movie["profiles"][0]["id"].as_i64().unwrap() as i32);
    let file = movie_files::ActiveModel {
        movie_id: Set(movie["id"].as_i64().unwrap() as i32),
        relative_path: Set(name.into()),
        size: Set(5),
        quality_id: Set(7),
        movie_profile_id: Set(profile),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    (i64::from(file.id), folder)
}

/// The movie folder with one symlinked file, linked to `target` and recorded.
#[cfg(unix)]
async fn with_symlinked_file(
    lib: &Library,
    movie: &Value,
    name: &str,
    target: &std::path::Path,
    managed: bool,
) -> (i64, PathBuf) {
    use std::os::unix::fs::symlink;

    let folder = lib.dir.path().join(movie["folderName"].as_str().unwrap());
    let link = folder.join(name);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(target, &link).unwrap();
    let size = i64::try_from(std::fs::metadata(target).unwrap().len()).unwrap();
    let profile = managed.then(|| movie["profiles"][0]["id"].as_i64().unwrap() as i32);
    let file = movie_files::ActiveModel {
        movie_id: Set(movie["id"].as_i64().unwrap() as i32),
        relative_path: Set(name.into()),
        size: Set(size),
        quality_id: Set(7),
        movie_profile_id: Set(profile),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    (i64::from(file.id), folder)
}

#[tokio::test]
async fn files_are_listed_and_deleted_from_disk_and_library() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let path = format!("{MOVIES}/{}", movie["id"]);
    let (managed, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let (unmanaged, _) = with_file(&lib, &movie, "Extended.mkv", false).await;

    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{path}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let by_name = |name: &str| {
        files
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["relativePath"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by_name("Matrix.mkv")["managed"], true);
    assert_eq!(by_name("Extended.mkv")["managed"], false);
    assert_eq!(by_name("Extended.mkv")["movieProfileId"], Value::Null);
    let (_, one) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(one["profiles"][0]["fileId"], managed);

    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/files/{unmanaged}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!folder.join("Extended.mkv").exists());
    assert!(folder.join("Matrix.mkv").exists(), "the other file stays");
    let (status, _) = lib
        .app
        .owner(Method::DELETE, &format!("{path}/files/{unmanaged}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("{path}/files"), None)
        .await;
    assert_eq!(files.as_array().unwrap().len(), 1);
}

async fn add_qb_client(lib: &Library, server: &MockServer) -> i32 {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "qBit",
                "kind": "qbittorrent",
                "url": server.uri(),
                "username": "admin",
                "password": "pw",
                "category": "radarr",
                "removeCompleted": true,
                "enabled": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap() as i32
}

fn open_obligation() -> SeedObligation {
    SeedObligation::new(Some(1.5), Some(172_800), SeedRule::Both).expect("obligation")
}

#[tokio::test]
async fn deleting_a_library_file_does_not_remove_the_torrent() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let (managed, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = add_qb_client(&lib, &qb).await;
    let download = db::downloads::create_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "a".repeat(40),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 9,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&open_obligation()),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{managed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.join("Matrix.mkv").exists());
    assert_eq!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "imported"
    );
    qb.verify().await;
}

#[tokio::test]
async fn upgrading_a_library_file_does_not_remove_the_torrent() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "renameMovies": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let relative = "The.Matrix.1999.1080p.BluRay.mkv";
    let (_, folder) = with_file(&lib, &movie, relative, true).await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc123; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .mount(&qb)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", "radarr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": "b".repeat(40),
            "name": "The.Matrix.1999.1080p.BluRay",
            "category": "radarr",
            "state": "stoppedUP",
            "progress": 1.0,
            "ratio": 1.5,
            "seeding_time": 3_600,
            "ratio_limit": 1.0,
            "seeding_time_limit": -1,
        }])))
        .mount(&qb)
        .await;
    let client_id = add_qb_client(&lib, &qb).await;
    let imported = db::downloads::create_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "b".repeat(40),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 9,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&open_obligation()),
    )
    .await
    .unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let source = downloads.path().join(relative);
    std::fs::write(&source, b"new movie").unwrap();
    let upgrade = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "upgrade-file".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 9,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&lib.app.state.db, upgrade.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&lib.app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    assert_eq!(std::fs::read(folder.join(relative)).unwrap(), b"new movie");
    assert_eq!(
        db::downloads::find(&lib.app.state.db, imported.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "imported"
    );
    api::downloads::Poller::new()
        .poll(&lib.app.state, 1_000, 2)
        .await
        .unwrap();
    qb.verify().await;
}

#[tokio::test]
async fn deleting_a_movie_does_not_remove_the_torrent() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let (_, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = add_qb_client(&lib, &qb).await;
    db::downloads::create_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "c".repeat(40),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&open_obligation()),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.exists());
    assert!(qb.received_requests().await.unwrap_or_default().is_empty());
    qb.verify().await;
}

#[tokio::test]
async fn deleting_a_movie_file_stored_with_an_absolute_path_removes_it_and_its_row() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_str().unwrap().to_owned()),
        size: Set(5),
        quality_id: Set(7),
        movie_profile_id: Set(Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!file.exists(), "the stored absolute file is deleted");
    assert!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
    let (status, history) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/history?movieId={movie_id}&event=deleted"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["total"], 1, "{history}");
    assert_eq!(history["items"][0]["event"], "deleted", "{history}");
    assert_eq!(history["items"][0]["movieTitle"], "The Matrix", "{history}");
    assert_eq!(history["items"][0]["data"]["fileId"], row.id, "{history}");
}

#[tokio::test]
async fn deleting_a_movie_file_outside_the_library_folders_is_refused() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let outside = tempfile::tempdir().unwrap();
    let folder = outside.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_str().unwrap().to_owned()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(file.exists(), "a file outside the library folders stays");
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_a_movie_file_in_another_library_needs_that_librarys_delete_permission() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (status, kids) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids}");
    let kids_id = kids["id"].as_i64().unwrap();
    let other_root = tempfile::tempdir().unwrap();
    let folder = other_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": other_root.path().to_str().unwrap(),
                "libraryId": kids_id,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_str().unwrap().to_owned()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let (user_id, cookie, _role) = lib.app.member("movies@example.com", &[]).await;
    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    lib.app
        .add_scoped_role(&user_id, &["library:delete"], &[default_lib])
        .await;

    let (status, _cookie, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            Some(&cookie),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert!(file.exists(), "the other library's file stays");
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_an_outside_movie_file_discards_subtitles_and_prunes_the_folder() {
    for with_bin in [false, true] {
        let server = MockServer::start().await;
        tmdb_movie(&server).await;
        let lib = library(&server).await;
        let movie = add(&lib).await;
        let movie_id = movie["id"].as_i64().unwrap() as i32;
        let second_root = tempfile::tempdir().unwrap();
        let folder = second_root.path().join("The Matrix (1999)");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("uhd.mkv");
        std::fs::write(&file, b"video").unwrap();
        let subtitle = folder.join("uhd.en.srt");
        std::fs::write(&subtitle, b"english").unwrap();
        let sidecar = folder.join("uhd.ass");
        std::fs::write(&sidecar, b"styled").unwrap();
        let (status, reply) = lib
            .app
            .owner(
                Method::POST,
                "/api/v1/root-folders",
                Some(json!({ "path": second_root.path().to_str().unwrap() })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        let bin = tempfile::tempdir().unwrap();
        if with_bin {
            db::settings::set_string(
                &lib.app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let file_text = file.to_string_lossy().to_string();
        let row = movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(file_text.clone()),
            size: Set(5),
            quality_id: Set(7),
            movie_profile_id: Set(Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32)),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&lib.app.state.db)
        .await
        .unwrap();
        db::subtitles::record_external(
            &lib.app.state.db,
            db::subtitles::Target::MovieFile(row.id),
            &[db::subtitles::Found {
                language: "en".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: subtitle.to_string_lossy().to_string(),
            }],
        )
        .await
        .unwrap();
        db::history::record_imported(
            &lib.app.state.db,
            movie_id,
            json!({
                "fileId": row.id,
                "relativePath": file_text,
                "sidecars": ["uhd.ass"],
            })
            .to_string(),
        )
        .await
        .unwrap();

        let (status, reply) = lib
            .app
            .owner(
                Method::DELETE,
                &format!("{MOVIES}/{movie_id}/files/{}", row.id),
                None,
            )
            .await;

        assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
        assert!(!file.exists(), "the outside movie file is gone");
        assert!(!subtitle.exists(), "its subtitle row file is gone");
        assert!(!sidecar.exists(), "its history sidecar file is gone");
        assert!(
            !folder.exists(),
            "the empty movie folder under the second root is pruned"
        );
        assert!(second_root.path().exists(), "the root folder stays");
        assert!(
            db::movies::files_of(&lib.app.state.db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
        if with_bin {
            assert!(
                std::fs::read_dir(bin.path()).unwrap().next().is_some(),
                "the discarded files are in the recycle bin"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_an_outside_movie_file_through_a_symlinked_folder_is_refused() {
    use std::os::unix::fs::symlink;

    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let escaped = outside.path().join("uhd.mkv");
    std::fs::write(&escaped, b"video").unwrap();
    symlink(outside.path(), folder.join("Extras")).unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let stored = folder.join("Extras").join("uhd.mkv");
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(stored.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(escaped.exists());
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_a_movie_file_under_a_show_root_folder_is_refused() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let show_root = tempfile::tempdir().unwrap();
    let folder = show_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": show_root.path().to_str().unwrap(),
                "mediaKind": "show",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(file.exists());
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_a_movie_file_with_a_climbing_relative_path_is_refused() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let escaped = lib.dir.path().join("escape.mkv");
    std::fs::write(&escaped, b"video").unwrap();
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set("../escape.mkv".into()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(escaped.exists());
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn deleting_an_absolute_movie_file_works_when_the_movie_folder_name_is_unsafe() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let mut stored: db::entities::movies::ActiveModel =
        db::entities::movies::Entity::find_by_id(movie_id)
            .one(&lib.app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    stored.folder_name = Set("../escape".into());
    stored.update(&lib.app.state.db).await.unwrap();
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{}", row.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!file.exists());
    assert!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn deleting_a_movie_with_files_discards_outside_files_and_subtitles() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let subtitle = folder.join("uhd.en.srt");
    std::fs::write(&subtitle, b"english").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(row.id),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: subtitle.to_string_lossy().to_string(),
        }],
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!file.exists(), "the outside movie file is discarded");
    assert!(!subtitle.exists(), "its subtitle file is discarded");
    assert!(!movie_folder.exists(), "the movie folder is discarded");
    assert!(!folder.exists(), "the empty outside folder is pruned");
    assert!(second_root.path().exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_with_files_reports_what_was_removed_when_a_later_discard_fails() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let second_root = tempfile::tempdir().unwrap();
    let good_dir = second_root.path().join("a-good");
    let blocked_dir = second_root.path().join("z-blocked");
    std::fs::create_dir_all(&good_dir).unwrap();
    std::fs::create_dir_all(&blocked_dir).unwrap();
    let good = good_dir.join("good.mkv");
    // A file name over the filesystem limit cannot be read or removed, even
    // by root, so the discard of this file always fails.
    let blocked = blocked_dir.join(format!("{}.mkv", "x".repeat(300)));
    std::fs::write(&good, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    for path in [&good, &blocked] {
        movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(path.to_string_lossy().to_string()),
            size: Set(5),
            quality_id: Set(7),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&lib.app.state.db)
        .await
        .unwrap();
    }

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "recycle_bin_discard_failed", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("Some files were already removed"),
        "{detail}"
    );
    assert!(detail.contains("Matrix.mkv"), "{detail}");
    let good_text = good.to_string_lossy().into_owned();
    let blocked_text = blocked.to_string_lossy().into_owned();
    assert!(detail.contains(&good_text), "{detail}");
    assert!(detail.contains(&blocked_text), "{detail}");
    assert!(detail.contains("Not removed"), "{detail}");
    assert!(!movie_folder.exists(), "the movie folder was discarded");
    assert!(!good.exists(), "the first outside file was discarded");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie stays in the library");
    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let files = files.as_array().unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0]["relativePath"], blocked_text);
}

#[tokio::test]
async fn deleting_a_shared_movie_folder_reports_only_discarded_files_when_a_later_discard_fails() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let outer_id =
        seed_movie_in_root(&lib.app.state.db, lib.root as i32, 921, "Outer (2020)").await;
    seed_movie_in_root(
        &lib.app.state.db,
        lib.root as i32,
        922,
        "Outer (2020)/Inner (2021)",
    )
    .await;
    let outer_dir = lib.dir.path().join("Outer (2020)");
    let inner_dir = outer_dir.join("Inner (2021)");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(outer_dir.join("outer.mkv"), b"video").unwrap();
    std::fs::write(inner_dir.join("inner.mkv"), b"video").unwrap();
    let second_root = tempfile::tempdir().unwrap();
    let good_dir = second_root.path().join("a-good");
    let blocked_dir = second_root.path().join("z-blocked");
    std::fs::create_dir_all(&good_dir).unwrap();
    std::fs::create_dir_all(&blocked_dir).unwrap();
    let good = good_dir.join("good.mkv");
    let blocked = blocked_dir.join(format!("{}.mkv", "x".repeat(300)));
    std::fs::write(&good, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    for path in [&good, &blocked] {
        movie_files::ActiveModel {
            movie_id: Set(outer_id),
            relative_path: Set(path.to_string_lossy().to_string()),
            size: Set(5),
            quality_id: Set(7),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&lib.app.state.db)
        .await
        .unwrap();
    }

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{outer_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "recycle_bin_discard_failed", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("Some files were already removed"),
        "{detail}"
    );
    assert!(!detail.contains("Outer (2020)"), "{detail}");
    let good_text = good.to_string_lossy().into_owned();
    let blocked_text = blocked.to_string_lossy().into_owned();
    assert!(detail.contains(&good_text), "{detail}");
    assert!(detail.contains(&blocked_text), "{detail}");
    assert!(!good.exists(), "the first outside file was discarded");
    assert!(inner_dir.join("inner.mkv").exists());
    assert!(outer_dir.join("outer.mkv").exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{outer_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie stays in the library");
}

#[tokio::test]
async fn deleting_with_files_keeps_rows_under_an_unavailable_outside_root() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    // A stored absolute file under the movie root, outside the movie folder,
    // that is missing on disk. The root still holds the movie folder before
    // the folder discard, so it passes the pre-delete root check. After the
    // folder discard the root is empty and the file cannot be verified.
    let outside = lib.dir.path().join("outside.mkv");
    let outside_text = outside.to_string_lossy().into_owned();
    movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(outside_text.clone()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("is empty"), "{detail}");
    assert!(
        detail.contains("Some files were already removed"),
        "{detail}"
    );
    assert!(detail.contains("Matrix.mkv"), "{detail}");
    assert!(detail.contains("Not verified"), "{detail}");
    assert!(detail.contains(&outside_text), "{detail}");
    assert!(!movie_folder.exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie stays in the library");
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    let files = files.as_array().unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0]["relativePath"], outside_text);
}

#[tokio::test]
async fn deleting_with_files_keeps_rows_and_reports_when_reconciliation_fails() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, _movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let second_root = tempfile::tempdir().unwrap();
    let good_dir = second_root.path().join("a-good");
    let blocked_dir = second_root.path().join("z-blocked");
    std::fs::create_dir_all(&good_dir).unwrap();
    std::fs::create_dir_all(&blocked_dir).unwrap();
    let good = good_dir.join("good.mkv");
    let blocked = blocked_dir.join(format!("{}.mkv", "x".repeat(300)));
    std::fs::write(&good, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    for path in [&good, &blocked] {
        movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(path.to_string_lossy().to_string()),
            size: Set(5),
            quality_id: Set(7),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&lib.app.state.db)
        .await
        .unwrap();
    }
    lib.app
        .state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_movie_file_delete \
             BEFORE DELETE ON movie_files \
             BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
        )
        .await
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "recycle_bin_discard_failed", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("Nothing was deleted"), "{detail}");
    assert!(
        detail.contains("Some files were already removed"),
        "{detail}"
    );
    assert!(detail.contains("could not be updated"), "{detail}");
    assert!(detail.contains("Matrix.mkv"), "{detail}");
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    assert_eq!(files.as_array().unwrap().len(), 3, "{files}");
}

#[tokio::test]
async fn deleting_with_files_reconciles_rows_when_the_movie_delete_fails() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    lib.app
        .state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_movie_delete \
             BEFORE DELETE ON movies \
             BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
        )
        .await
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "internal", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("Some files were already removed"),
        "{detail}"
    );
    assert!(detail.contains("Matrix.mkv"), "{detail}");
    assert!(
        detail.contains("stored files now match the disk"),
        "{detail}"
    );
    assert!(!movie_folder.exists());
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    assert!(files.as_array().unwrap().is_empty(), "{files}");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie stays in the library");
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_with_files_refuses_a_folder_through_a_symlinked_parent() {
    use std::os::unix::fs::symlink;

    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let real = lib.dir.path().join("Real");
    let child = real.join("Child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("film.mkv"), b"video").unwrap();
    symlink(&real, lib.dir.path().join("Alias")).unwrap();
    let mut stored: movies::ActiveModel = movies::Entity::find_by_id(movie_id)
        .one(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    stored.folder_name = Set("Alias/Child".into());
    stored.update(&lib.app.state.db).await.unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "internal", "{reply}");
    assert!(
        child.join("film.mkv").exists(),
        "the folder behind the symlink must stay"
    );
}

#[tokio::test]
async fn deleting_a_movie_with_files_checks_delete_permission_on_an_outside_library() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let (status, kids) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids}");
    let kids_id = kids["id"].as_i64().unwrap();
    let other_root = tempfile::tempdir().unwrap();
    let folder = other_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": other_root.path().to_str().unwrap(),
                "libraryId": kids_id,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let (user_id, cookie, _role) = lib.app.member("movies-delete@example.com", &[]).await;
    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    lib.app
        .add_scoped_role(&user_id, &["library:delete"], &[default_lib])
        .await;

    let (status, _cookie, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            Some(&cookie),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert!(file.exists(), "the other library's file stays");
    assert!(movie_folder.exists(), "the movie folder stays");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn deleting_a_movie_with_an_import_failed_download_is_a_409_and_lists_it() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let id = movie["id"].as_i64().unwrap() as i32;
    let path = format!("{MOVIES}/{id}");
    let (_, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: id,
            movie_profile_id: Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-movie".into(),
            release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{path}?deleteFiles=true&addImportExclusion=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "active_downloads");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("The.Matrix.1999.1080p.BluRay.x264-GRP"),
        "{detail}"
    );
    assert!(detail.contains("importFailed"), "{detail}");
    // Nothing changed: the movie, its download row and its folder survive,
    // and the exclusion is not recorded on a refused delete.
    let (status, _) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(folder.join("Matrix.mkv").exists());
    assert!(
        !db::import_exclusions::is_movie_excluded(&lib.app.state.db, 603)
            .await
            .unwrap()
    );

    // A finished download row does not block the delete, and goes with it.
    db::downloads::mark_removed(&lib.app.state.db, download.id, false, "Removed from queue")
        .await
        .unwrap();
    let (status, reply) = lib
        .app
        .owner(Method::DELETE, &format!("{path}?deleteFiles=true"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.exists());
    assert!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn imported_and_failed_download_rows_do_not_block_a_movie_delete() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let id = movie["id"].as_i64().unwrap() as i32;
    let profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let mut finished = Vec::new();
    for (client_id, state) in [("done-movie", "imported"), ("failed-movie", "failed")] {
        let row = db::downloads::create(
            &lib.app.state.db,
            db::downloads::NewDownload {
                movie_id: id,
                movie_profile_id: Some(profile_id),
                indexer_id: None,
                download_client_id: None,
                client_download_id: client_id.into(),
                release_title: format!("The.Matrix.1999.1080p.{state}"),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: state.into(),
            },
        )
        .await
        .unwrap();
        finished.push(row.id);
    }

    let (status, reply) = lib
        .app
        .owner(Method::DELETE, &format!("{MOVIES}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    for row in finished {
        assert!(
            db::downloads::find(&lib.app.state.db, row)
                .await
                .unwrap()
                .is_none(),
            "final download row {row} went with the movie"
        );
    }
}

#[tokio::test]
async fn deleting_without_files_leaves_the_folder_untouched() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (_, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let path = format!("{MOVIES}/{}", movie["id"]);

    let (status, _) = lib.app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(folder.join("Matrix.mkv").exists());
    let (status, _) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib.app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_with_files_removes_the_folder_and_only_that_folder() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (_, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let neighbour = lib.dir.path().join("Other (2000)");
    std::fs::create_dir(&neighbour).unwrap();

    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!folder.exists());
    assert!(neighbour.exists());
    assert!(lib.dir.path().exists(), "the root folder stays");
}

#[tokio::test]
async fn adding_a_movie_with_a_nested_or_containing_folder_is_a_409() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;

    // New folder inside an existing movie folder.
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "movieFolder": "{Movie Title} ({Release Year})/Nested" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    seed_movie_in_root(&lib.app.state.db, lib.root as i32, 901, "The Matrix (1999)").await;
    let (status, reply) = lib
        .app
        .owner(Method::POST, MOVIES, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "folder_taken");
    assert_eq!(db::movies::list(&lib.app.state.db).await.unwrap().len(), 1);

    // New folder around an existing nested movie folder.
    let second_dir = tempfile::tempdir().unwrap();
    let (status, root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_dir.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let root_b = root["id"].as_i64().unwrap() as i32;
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "movieFolder": "{Movie Title} ({Release Year})" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    seed_movie_in_root(&lib.app.state.db, root_b, 902, "The Matrix (1999)/Nested").await;
    let mut body = add_body(&lib);
    body["rootFolderId"] = json!(root_b);
    let (status, reply) = lib.app.owner(Method::POST, MOVIES, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "folder_taken");
    assert_eq!(db::movies::list(&lib.app.state.db).await.unwrap().len(), 2);
}

#[tokio::test]
async fn deleting_a_movie_with_files_keeps_or_removes_a_nested_folder() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let outer_id =
        seed_movie_in_root(&lib.app.state.db, lib.root as i32, 911, "Outer (2020)").await;
    let inner_id = seed_movie_in_root(
        &lib.app.state.db,
        lib.root as i32,
        912,
        "Outer (2020)/Inner (2021)",
    )
    .await;
    let outer_dir = lib.dir.path().join("Outer (2020)");
    let inner_dir = outer_dir.join("Inner (2021)");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(outer_dir.join("outer.mkv"), b"video").unwrap();
    std::fs::write(inner_dir.join("inner.mkv"), b"video").unwrap();

    // Deleting the outer title keeps the folder that holds the inner one.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{outer_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(inner_dir.join("inner.mkv").exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::movies::find(&lib.app.state.db, inner_id)
            .await
            .unwrap()
            .is_some()
    );

    // Deleting the inner title removes only its own folder.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{inner_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!inner_dir.exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::movies::find(&lib.app.state.db, inner_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_movie_from_a_slash_folder_template_imports_and_deletes() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "movieFolder": "{Movie Collection}/{Movie Title} ({Release Year})" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let movie = add(&lib).await;
    assert_eq!(
        movie["folderName"],
        "The Matrix Collection/The Matrix (1999)"
    );
    let folder = lib
        .dir
        .path()
        .join("The Matrix Collection/The Matrix (1999)");

    let source = lib.dir.path().join("The.Matrix.1999.1080p.BluRay.mkv");
    std::fs::write(&source, b"movie").unwrap();
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: movie["id"].as_i64().unwrap() as i32,
            movie_profile_id: Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "slash-template".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&lib.app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&lib.app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));
    let imported = folder.join("The.Matrix.1999.1080p.BluRay.mkv");
    assert!(imported.exists(), "imported file at {}", imported.display());

    let (status, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("{MOVIES}/{}/files", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let file_id = files.as_array().unwrap()[0]["id"].as_i64().unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{file_id}", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!imported.exists());
    assert!(folder.exists(), "the leaf folder stays after a file delete");

    // A new file on disk, as another import would place it, so the movie
    // delete with files has a folder to discard.
    with_file(&lib, &movie, "second.mkv", false).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.exists(), "the leaf folder is discarded");
    assert!(
        folder.parent().unwrap().exists(),
        "the collection folder stays"
    );
    assert!(lib.dir.path().exists(), "the root folder stays");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_rescan_keeps_and_updates_a_file_stored_at_its_absolute_path() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    std::fs::create_dir_all(lib.dir.path().join("The Matrix (1999)")).unwrap();
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_str().unwrap().to_owned()),
        size: Set(1),
        quality_id: Set(7),
        movie_profile_id: Set(Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/library/rescan",
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["filesRemoved"], 0, "{reply}");
    assert_eq!(reply["filesUpdated"], 1, "{reply}");
    let files = db::movies::files_of(&lib.app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, row.id);
    assert_eq!(files[0].size, 5);
    assert!(file.exists());
}

#[tokio::test]
async fn a_rescan_keeps_an_absolute_row_while_its_root_folder_is_unseen_or_unavailable() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    std::fs::create_dir_all(lib.dir.path().join("The Matrix (1999)")).unwrap();
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("uhd.mkv");
    std::fs::write(&file, b"video").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let second_root_id = reply["id"].as_i64().unwrap() as i32;
    movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(file.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(7),
        movie_profile_id: Set(Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let rescan = || async {
        let (status, reply) = lib
            .app
            .owner(
                Method::POST,
                "/api/v1/library/rescan",
                Some(json!({ "rootFolderId": lib.root })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    };

    // The second root's disk is offline.
    std::fs::remove_dir_all(second_root.path()).unwrap();
    let reply = rescan().await;
    assert_eq!(reply["filesRemoved"], 0, "{reply}");
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );

    // The mount point is back but empty, and the file is missing.
    std::fs::create_dir_all(second_root.path()).unwrap();
    let reply = rescan().await;
    assert_eq!(reply["filesRemoved"], 0, "{reply}");
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );

    // The root folder is no longer registered.
    db::root_folders::delete(&lib.app.state.db, second_root_id)
        .await
        .unwrap();
    let reply = rescan().await;
    assert_eq!(reply["filesRemoved"], 0, "{reply}");
    assert_eq!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .len(),
        1
    );

    // Registered, readable and non-empty: a missing file is really gone.
    db::root_folders::create_for_kind(
        &lib.app.state.db,
        second_root.path().to_string_lossy().to_string(),
        db::profiles::MOVIE,
    )
    .await
    .unwrap();
    std::fs::write(second_root.path().join("neighbour.mkv"), b"keep").unwrap();
    let reply = rescan().await;
    assert_eq!(reply["filesRemoved"], 1, "{reply}");
    assert!(
        db::movies::files_of(&lib.app.state.db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_rescan_keeps_a_recorded_file_in_a_deep_or_extras_sub_folder() {
    for (template, relative) in [
        (
            "{Quality Full}/{Movie Title}/{Release Year}/{Movie Title} ({Release Year})",
            "Bluray-1080p/The Matrix/1999/The Matrix (1999).mkv",
        ),
        (
            "Extras/{Movie Title} ({Release Year})",
            "Extras/The Matrix (1999).mkv",
        ),
        (
            "Other/{Movie Title} ({Release Year})",
            "Other/The Matrix (1999).mkv",
        ),
    ] {
        let server = MockServer::start().await;
        tmdb_movie(&server).await;
        let lib = library(&server).await;
        let (status, reply) = lib
            .app
            .owner(
                Method::PUT,
                "/api/v1/settings/naming",
                Some(json!({
                    "renameMovies": true,
                    "movieFile": template,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{template}: {reply}");
        let movie = add(&lib).await;
        let movie_id = movie["id"].as_i64().unwrap() as i32;
        let source = lib.dir.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        std::fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &lib.app.state.db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "deep-or-extras-folder".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&lib.app.state.db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let summary = api::importer::run_pending(&lib.app.state).await;
        assert_eq!((summary.imported, summary.failed), (1, 0), "{template}");
        let imported = lib.dir.path().join("The Matrix (1999)").join(relative);
        assert!(imported.exists(), "{template}: {}", imported.display());

        let (status, reply) = lib
            .app
            .owner(
                Method::POST,
                "/api/v1/library/rescan",
                Some(json!({ "rootFolderId": lib.root })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["filesRemoved"], 0, "{template}: {reply}");
        let (status, files) = lib
            .app
            .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{files}");
        let files = files.as_array().unwrap();
        assert_eq!(files.len(), 1, "{template}: {files:?}");
        assert_eq!(files[0]["relativePath"], relative, "{template}");
        assert!(imported.exists(), "{template}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_movie_file_is_deleted_without_touching_its_target() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.mkv");
    std::fs::write(&target, b"original movie").unwrap();
    let (file_id, folder) = with_symlinked_file(&lib, &movie, "Matrix.mkv", &target, true).await;
    let link = folder.join("Matrix.mkv");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{file_id}", movie["id"]),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(
        std::fs::symlink_metadata(&link).is_err(),
        "the link is gone"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"original movie");
    let files = db::movies::files_of(&lib.app.state.db, movie["id"].as_i64().unwrap() as i32)
        .await
        .unwrap();
    assert!(files.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_movie_file_is_upgraded_without_touching_its_target() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "renameMovies": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let movie = add(&lib).await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.mkv");
    std::fs::write(&target, b"old movie").unwrap();
    let relative = "The.Matrix.1999.1080p.BluRay.mkv";
    let (_, folder) = with_symlinked_file(&lib, &movie, relative, &target, true).await;
    let link = folder.join(relative);
    let downloads = tempfile::tempdir().unwrap();
    let source = downloads.path().join(relative);
    std::fs::write(&source, b"new movie").unwrap();
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: movie["id"].as_i64().unwrap() as i32,
            movie_profile_id: Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "symlinked-movie-upgrade".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 9,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&lib.app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&lib.app.state).await;

    assert_eq!((summary.imported, summary.failed), (1, 0));
    let metadata = std::fs::symlink_metadata(&link).unwrap();
    assert!(
        !metadata.file_type().is_symlink(),
        "the link is replaced by the new file"
    );
    assert_eq!(std::fs::read(&link).unwrap(), b"new movie");
    assert_eq!(std::fs::read(&target).unwrap(), b"old movie");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_movie_file_survives_a_rescan() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.mkv");
    std::fs::write(&target, b"movie").unwrap();
    let (_, folder) = with_symlinked_file(&lib, &movie, "Matrix.mkv", &target, true).await;
    with_symlinked_file(&lib, &movie, "Extras/Extra.mkv", &target, false).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/library/rescan",
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["filesRemoved"], 0, "{reply}");
    assert_eq!(reply["filesUpdated"], 0, "{reply}");
    assert_eq!(reply["filesAdded"], 0, "{reply}");
    let (status, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("{MOVIES}/{}/files", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files.as_array().unwrap().len(), 2, "{files}");
    assert!(
        std::fs::symlink_metadata(folder.join("Matrix.mkv"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::symlink_metadata(folder.join("Extras/Extra.mkv"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"movie");
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_through_a_symlinked_sub_folder_is_refused() {
    use std::os::unix::fs::symlink;

    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let outside = tempfile::tempdir().unwrap();
    let escaped = outside.path().join("Matrix.mkv");
    std::fs::write(&escaped, b"outside").unwrap();
    let folder = lib.dir.path().join(movie["folderName"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    symlink(outside.path(), folder.join("Extras")).unwrap();
    let file = movie_files::ActiveModel {
        movie_id: Set(movie["id"].as_i64().unwrap() as i32),
        relative_path: Set("Extras/Matrix.mkv".into()),
        size: Set(7),
        quality_id: Set(7),
        movie_profile_id: Set(Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{}", movie["id"], file.id),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert_eq!(std::fs::read(&escaped).unwrap(), b"outside");
    let files = db::movies::files_of(&lib.app.state.db, movie["id"].as_i64().unwrap() as i32)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
}

#[tokio::test]
async fn a_movie_from_a_slash_file_template_imports_scans_renames_and_deletes() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({
                "renameMovies": true,
                "movieFile": "{Quality Full}/{Movie Title} ({Release Year})",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let folder = lib.dir.path().join("The Matrix (1999)");
    let source = lib.dir.path().join("The.Matrix.1999.1080p.BluRay.mkv");
    std::fs::write(&source, b"movie").unwrap();
    std::fs::write(
        lib.dir.path().join("The.Matrix.1999.1080p.BluRay.en.srt"),
        b"english",
    )
    .unwrap();
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(movie["profiles"][0]["id"].as_i64().unwrap() as i32),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "slash-file-template".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&lib.app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&lib.app.state).await;
    assert_eq!((summary.imported, summary.failed), (1, 0));

    let sub_folder = folder.join("Bluray-1080p");
    let imported = sub_folder.join("The Matrix (1999).mkv");
    assert!(imported.exists(), "imported file at {}", imported.display());
    assert_eq!(std::fs::read(&imported).unwrap(), b"movie");
    assert_eq!(
        std::fs::read(sub_folder.join("The Matrix (1999).en.srt")).unwrap(),
        b"english"
    );
    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert_eq!(
        files[0]["relativePath"],
        "Bluray-1080p/The Matrix (1999).mkv"
    );
    let (status, subtitles) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/subtitles"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{subtitles}");
    assert_eq!(
        subtitles["subtitles"][0]["relativePath"],
        "Bluray-1080p/The Matrix (1999).en.srt"
    );

    // A disk scan leaves the stored sub-folder path and sidecar alone.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/library/rescan",
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["filesRemoved"], 0);
    assert_eq!(reply["filesAdded"], 0);
    assert_eq!(reply["filesUpdated"], 0);

    // Renaming the file inside the sub-folder is picked up by the scan.
    let renamed = sub_folder.join("The Matrix (1999) REPLACED.mkv");
    std::fs::rename(&imported, &renamed).unwrap();
    let old_sidecar = sub_folder.join("The Matrix (1999).en.srt");
    let new_sidecar = sub_folder.join("The Matrix (1999) REPLACED.en.srt");
    std::fs::rename(&old_sidecar, &new_sidecar).unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/library/rescan",
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["filesRemoved"], 1);
    assert_eq!(reply["filesAdded"], 1);
    assert_eq!(reply["filesMatched"], 1);
    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert_eq!(
        files[0]["relativePath"],
        "Bluray-1080p/The Matrix (1999) REPLACED.mkv"
    );
    let file_id = files[0]["id"].as_i64().unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}/files/{file_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!renamed.exists());
    assert!(!new_sidecar.exists());
    assert!(!sub_folder.exists(), "the empty sub-folder is pruned");
    assert!(folder.exists(), "the movie folder stays");

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(
        !folder.exists(),
        "the movie folder including the sub-folder goes"
    );
}

#[tokio::test]
async fn deleting_with_files_works_when_the_folder_is_already_gone() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    // The root survives with other content, so a missing title folder counts
    // as discarded.
    let neighbour = lib.dir.path().join("neighbour.mkv");
    std::fs::write(&neighbour, b"keep").unwrap();
    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(neighbour.exists());
}

#[tokio::test]
async fn deleting_with_files_with_a_bin_works_when_the_folder_is_already_gone() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let neighbour = lib.dir.path().join("neighbour.mkv");
    std::fs::write(&neighbour, b"keep").unwrap();
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(neighbour.exists());
    assert!(
        std::fs::read_dir(bin.path()).unwrap().next().is_none(),
        "no empty timestamp folder may be left in the bin"
    );
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_missing_movie_file_with_a_bin_removes_only_its_row() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (fid, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    std::fs::remove_file(folder.join("Matrix.mkv")).unwrap();
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{fid}", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(
        std::fs::read_dir(bin.path()).unwrap().next().is_none(),
        "no empty timestamp folder may be left in the bin"
    );
    let (_, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("{MOVIES}/{}/files", movie["id"]),
            None,
        )
        .await;
    assert!(files.as_array().unwrap().is_empty(), "{files}");
}

#[tokio::test]
async fn deleting_with_files_fails_when_the_root_folder_is_missing() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (fid, _) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();
    std::fs::remove_dir_all(lib.dir.path()).unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    assert_eq!(reply["title"], "Library root folder is not available");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("root folder"), "{detail}");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie must survive");
    assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{fid}", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    assert_eq!(reply["title"], "Library root folder is not available");
    let (_, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("{MOVIES}/{}/files", movie["id"]),
            None,
        )
        .await;
    assert_eq!(files.as_array().unwrap().len(), 1, "{files}");
}

#[tokio::test]
async fn deleting_with_files_without_a_bin_fails_when_the_root_folder_is_missing() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (fid, _) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    std::fs::remove_dir_all(lib.dir.path()).unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    assert_eq!(reply["title"], "Library root folder is not available");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("root folder"), "{detail}");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the movie must survive");

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}/files/{fid}", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    let (_, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("{MOVIES}/{}/files", movie["id"]),
            None,
        )
        .await;
    assert_eq!(files.as_array().unwrap().len(), 1, "{files}");
}

#[tokio::test]
async fn deleting_with_files_refuses_an_empty_root_when_the_folder_is_gone() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let bin = tempfile::tempdir().unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &lib.app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let (status, reply) = lib
            .app
            .owner(
                Method::DELETE,
                &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("is empty"), "{detail}");
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
            .await;
        assert_eq!(status, StatusCode::OK, "the movie must survive");
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn deleting_a_missing_movie_file_refuses_an_empty_root() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (fid, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    std::fs::remove_dir_all(folder).unwrap();
    let bin = tempfile::tempdir().unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &lib.app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let (status, reply) = lib
            .app
            .owner(
                Method::DELETE,
                &format!("{MOVIES}/{}/files/{fid}", movie["id"]),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("is empty"), "{detail}");
        let (_, files) = lib
            .app
            .owner(
                Method::GET,
                &format!("{MOVIES}/{}/files", movie["id"]),
                None,
            )
            .await;
        assert_eq!(files.as_array().unwrap().len(), 1, "{files}");
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn a_failed_folder_discard_deletes_nothing_and_says_so() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (_, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    // Force the discard to fail: a recycle bin path overlapping the root
    // folder is refused by `recycle_bin::discard`.
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &lib.dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{MOVIES}/{}?deleteFiles=true", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "recycle_bin_discard_failed", "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.starts_with("Nothing was deleted"), "{detail}");
    // The discard runs before the row goes, so both survive the failure.
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{}", movie["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(folder.join("Matrix.mkv").exists());
}

#[tokio::test]
async fn tags_are_created_renamed_and_deleted() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let app = &lib.app;

    let (status, tag) = app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": " 4K-HDR " })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{tag}");
    assert_eq!(tag["label"], "4k-hdr");
    let id = tag["id"].as_i64().unwrap();
    let path = format!("/api/v1/tags/{id}");

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "4k-hdr" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "label_taken");
    for bad in ["", "has space", "ünï", &"x".repeat(65)] {
        let (status, _) = app
            .owner(Method::POST, "/api/v1/tags", Some(json!({ "label": bad })))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad:?}");
    }

    let (status, renamed) = app
        .owner(Method::PATCH, &path, Some(json!({ "label": "uhd" })))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["label"], "uhd");
    let (status, _) = app
        .owner(
            Method::PATCH,
            "/api/v1/tags/9999",
            Some(json!({ "label": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, listed) = app.owner(Method::GET, "/api/v1/tags", None).await;
    assert_eq!(listed, json!([{ "id": id, "label": "uhd" }]));

    // A tag on a movie cannot be deleted.
    let movie = add(&lib).await;
    app.owner(
        Method::PATCH,
        &format!("{MOVIES}/{}", movie["id"]),
        Some(json!({ "tags": [id] })),
    )
    .await;
    let (status, reply) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "tag_in_use");
    app.owner(
        Method::PATCH,
        &format!("{MOVIES}/{}", movie["id"]),
        Some(json!({ "tags": [] })),
    )
    .await;
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn changes_are_audited() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    lib.app
        .owner(
            Method::PATCH,
            &format!("{MOVIES}/{}", movie["id"]),
            Some(json!({ "monitored": false })),
        )
        .await;
    let (_, audit) = lib.app.owner(Method::GET, "/api/v1/audit-log", None).await;
    let text = audit.to_string();
    assert!(
        text.contains("movie.created") && text.contains("movie.updated"),
        "{text}"
    );
}

#[tokio::test]
async fn every_route_needs_its_library_permission() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let path = format!("{MOVIES}/{}", movie["id"]);
    let profile = movie["profiles"][0]["id"].clone();
    let (_, reader, _) = lib.app.member("read@example.com", &["library:read"]).await;
    let (_, adder, _) = lib.app.member("add@example.com", &["library:add"]).await;
    let (_, editor, _) = lib.app.member("edit@example.com", &["library:edit"]).await;
    let (_, deleter, _) = lib.app.member("del@example.com", &["library:delete"]).await;

    let cases: Vec<(Method, String, Option<Value>, &str, &str)> = vec![
        (Method::GET, MOVIES.into(), None, "library:read", &reader),
        (Method::GET, path.clone(), None, "library:read", &reader),
        (
            Method::GET,
            format!("{path}/files"),
            None,
            "library:read",
            &reader,
        ),
        (
            Method::GET,
            "/api/v1/tags".into(),
            None,
            "library:read",
            &reader,
        ),
        (
            Method::POST,
            MOVIES.into(),
            Some(add_body(&lib)),
            "library:add",
            &adder,
        ),
        (
            Method::POST,
            format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": lib.uhd })),
            "library:add",
            &adder,
        ),
        (
            Method::PATCH,
            path.clone(),
            Some(json!({ "monitored": true })),
            "library:edit",
            &editor,
        ),
        (
            Method::POST,
            format!("{path}/profiles/{profile}/primary"),
            None,
            "library:edit",
            &editor,
        ),
        (
            Method::POST,
            "/api/v1/tags".into(),
            Some(json!({ "label": "x" })),
            "library:edit",
            &editor,
        ),
        (
            Method::DELETE,
            format!("{path}/profiles/{profile}"),
            None,
            "library:delete",
            &deleter,
        ),
        (
            Method::DELETE,
            format!("{path}/files/1"),
            None,
            "library:delete",
            &deleter,
        ),
        (
            Method::DELETE,
            path.clone(),
            None,
            "library:delete",
            &deleter,
        ),
    ];
    for (method, uri, body, permission, holder) in cases {
        // The permission holder passes the check (any status but 403).
        let (status, _, _) = lib
            .app
            .send(method.clone(), &uri, Some(holder), body.clone())
            .await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        // Another permission does not.
        let other = if permission == "library:read" {
            &deleter
        } else {
            &reader
        };
        let (status, _, reply) = lib.app.send(method.clone(), &uri, Some(other), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(reply["requiredPermission"], permission, "{method} {uri}");
    }
}

#[tokio::test]
async fn search_on_add_uses_the_automatic_search_switch() {
    let tmdb = MockServer::start().await;
    tmdb_movie(&tmdb).await;
    let lib = library(&tmdb).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Auto off",
                "url": indexer.uri(),
                "apiKey": "indexer-key",
                "categories": [2000],
                "enableAutomaticSearch": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            MOVIES,
            Some(json!({
                "tmdbId": 603,
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.hd],
                "monitored": true,
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        indexer
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "search on add counts as automatic search and must skip an indexer with it off"
    );
}

#[tokio::test]
async fn deleting_a_movie_file_checks_a_subtitle_in_another_library_root() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let (fid, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;

    let (status, other_lib) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Other" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_lib}");
    let other_lib_id = other_lib["id"].as_i64().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let (status, other_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": other_dir.path().to_str().unwrap(),
                "libraryId": other_lib_id,
                "mediaKind": "movie"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_root}");
    let subtitle_file = other_dir.path().join("Matrix.en.srt");
    std::fs::write(&subtitle_file, b"subtitle").unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(fid as i32),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: subtitle_file.to_string_lossy().into_owned(),
        }],
    )
    .await
    .unwrap();

    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let (user_id, cookie, _) = lib.app.member("scoped-movie@example.com", &[]).await;
    lib.app
        .add_scoped_role(
            &user_id,
            &["library:read", "library:edit", "library:delete"],
            &[default_lib],
        )
        .await;
    let path = format!("{MOVIES}/{movie_id}/files/{fid}");
    let (status, _, reply) = lib
        .app
        .send(Method::DELETE, &path, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    assert!(folder.join("Matrix.mkv").exists(), "the video stays");
    assert!(subtitle_file.exists(), "the subtitle stays");
    assert!(
        db::movies::find_file(&lib.app.state.db, movie_id as i32, fid as i32)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        db::subtitles::of_file(
            &lib.app.state.db,
            db::subtitles::Target::MovieFile(fid as i32)
        )
        .await
        .unwrap()
        .len(),
        1
    );
}

#[tokio::test]
async fn concurrent_movie_file_deletes_leave_one_row_and_one_history_entry() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let (fid, folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;
    // Both requests race past the disk discard to the row delete.
    std::fs::remove_file(folder.join("Matrix.mkv")).unwrap();
    let path = format!("{MOVIES}/{}/files/{fid}", movie["id"]);

    let (left, right) = tokio::join!(
        lib.app.owner(Method::DELETE, &path, None),
        lib.app.owner(Method::DELETE, &path, None),
    );
    let mut statuses = [left.0, right.0];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND],
        "{left:?} {right:?}"
    );
    let (status, history) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/history?movieId={}&event=deleted", movie["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["total"], 1, "{history}");
}

#[tokio::test]
async fn deleting_a_movie_with_files_checks_a_subtitle_in_another_library_root() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let movie = add(&lib).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let (_, movie_folder) = with_file(&lib, &movie, "Matrix.mkv", true).await;

    let (status, other_lib) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Other" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_lib}");
    let other_lib_id = other_lib["id"].as_i64().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let (status, other_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": other_dir.path().to_str().unwrap(),
                "libraryId": other_lib_id,
                "mediaKind": "movie"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_root}");
    let subtitle = other_dir.path().join("Elsewhere.en.srt");
    std::fs::write(&subtitle, b"subtitle").unwrap();

    let outside = lib.dir.path().join("Elsewhere").join("matrix.mkv");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, b"video").unwrap();
    let row = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(outside.to_string_lossy().into_owned()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(row.id),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: subtitle.to_string_lossy().into_owned(),
        }],
    )
    .await
    .unwrap();

    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let (user_id, cookie, _) = lib.app.member("scoped-movie-files@example.com", &[]).await;
    lib.app
        .add_scoped_role(&user_id, &["library:delete"], &[default_lib])
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{MOVIES}/{movie_id}?deleteFiles=true"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert!(movie_folder.exists(), "the movie folder stays");
    assert!(outside.exists(), "the outside video stays");
    assert!(subtitle.exists(), "the subtitle stays");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{MOVIES}/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}
