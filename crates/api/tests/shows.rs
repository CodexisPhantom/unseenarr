use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{
    episode_file_episodes, episode_files, role_permissions, roles, shows, user_role_libraries,
    user_roles,
};
use serde_json::{Value, json};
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
        Self::build(tmdb, None).await
    }

    async fn new_with_tvdb(tmdb: &MockServer, tvdb: &MockServer) -> Self {
        Self::build(tmdb, Some(tvdb)).await
    }

    async fn build(tmdb: &MockServer, tvdb: Option<&MockServer>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
        if let Some(tvdb) = tvdb {
            state.tvdb_base_url = tvdb.uri();
        }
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
                    "categories": [5000],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }
}

const SHOWS: &str = "/api/v1/shows";
const KEY: &str = "fixture-key-0123456789abcdef";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const EMPTY_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel></channel></rss>
"#;
/// Serialises the search-on-add tests in this module. It does not serialise
/// tests in other test binaries or modules.
static SEARCH_ON_ADD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn xml_body(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

async fn mount_empty_tv_indexer(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml_body(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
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
                .is_some_and(|query| query.contains("t=tvsearch"))
        })
}

/// An app whose TMDB key is set, with a real root folder.
struct Library {
    app: App,
    root: i64,
    dir: TempDir,
}

async fn library(server: &MockServer) -> Library {
    finish_library(App::new(server).await, false).await
}

/// An app with TMDB and TVDB keys set (TVDB first), with a real root folder.
async fn library_with_tvdb(tmdb: &MockServer, tvdb: &MockServer) -> Library {
    finish_library(App::new_with_tvdb(tmdb, tvdb).await, true).await
}

async fn finish_library(app: App, with_tvdb: bool) -> Library {
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    if with_tvdb {
        db::settings::set_secret(
            &app.state.db,
            &app.state.secrets,
            "tvdb.api_key",
            &db::secret::Secret::new("tvdb-test-key"),
        )
        .await
        .unwrap();
        db::settings::set_string(&app.state.db, "metadata.provider_order", "tvdb,tmdb")
            .await
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let (status, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": dir.path().to_str().unwrap(), "mediaKind": "show" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    Library {
        root: root["id"].as_i64().unwrap(),
        app,
        dir,
    }
}

fn episode(id: i64, number: i64, name: &str, air_date: Value) -> Value {
    json!({ "id": id, "episode_number": number, "name": name, "overview": "", "air_date": air_date, "runtime": 45 })
}

fn show_details_named(id: i64, title: &str) -> Value {
    json!({
        "id": id,
        "name": title,
        "original_name": format!("{title} (Original)"),
        "overview": "A show for tests.",
        "first_air_date": "2020-01-01",
        "poster_path": format!("/show{id}.jpg"),
        "status": "Returning Series",
        "episode_run_time": [45],
        "networks": [{ "id": 1, "name": "Test Network" }],
        "genres": [{ "id": 18, "name": "Drama" }],
        "external_ids": { "imdb_id": format!("tt100{id:04}"), "tvdb_id": 2000 + id as i32 },
        "alternative_titles": {
            "results": [
                { "iso_3166_1": "JP", "title": format!("{title} Romaji"), "type": "" }
            ]
        },
        "seasons": [
            { "season_number": 0, "name": "Specials", "air_date": "2019-12-24" },
            { "season_number": 1, "name": "Season 1", "air_date": "2020-01-01" },
            { "season_number": 2, "name": "Season 2", "air_date": "2021-01-01" }
        ]
    })
}

fn show_details_for(id: i64) -> Value {
    show_details_named(id, &format!("Test Show {id}"))
}

fn show_details() -> Value {
    show_details_for(1001)
}

async fn tmdb_show_for(server: &MockServer, id: i64) {
    tmdb_show_named(server, id, &format!("Test Show {id}")).await;
}

async fn tmdb_show_named(server: &MockServer, id: i64, title: &str) {
    let details = show_details_named(id, title);
    tmdb_show_with_details(server, id, &details).await;
}

async fn tmdb_show_with_details(server: &MockServer, id: i64, details: &Value) {
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{id}")))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json_body(&details.to_string(), 200))
        .mount(server)
        .await;
    // Episode TMDB ids are globally unique, so each show gets its own range.
    let base = id * 100_000;
    let seasons = [
        (
            0,
            json!({ "season_number": 0, "episodes": [episode(base + 9001, 1, "Special", json!("2019-12-24"))] }),
        ),
        (
            1,
            json!({ "season_number": 1, "episodes": [
                episode(base + 10011, 1, "Pilot", json!("2020-01-01")),
                episode(base + 10012, 2, "Distant", json!("2099-01-01")),
                episode(base + 10013, 3, "Unannounced", Value::Null),
            ] }),
        ),
        (
            2,
            json!({ "season_number": 2, "episodes": [episode(base + 10021, 1, "Return", json!("2021-06-01"))] }),
        ),
    ];
    for (number, body) in seasons {
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{id}/season/{number}")))
            .respond_with(json_body(&body.to_string(), 200))
            .mount(server)
            .await;
    }
}

async fn tmdb_anime_show(server: &MockServer) {
    let mut details = show_details_named(1001, "Anime Show");
    details["original_language"] = json!("ja");
    details["genres"] = json!([{ "id": 16, "name": "Animation" }]);
    details["keywords"] = json!({ "results": [] });
    tmdb_show_with_details(server, 1001, &details).await;
}

async fn tmdb_show(server: &MockServer) {
    tmdb_show_for(server, 1001).await;
}

const TVDB_LOGIN: &str = include_str!("../../../fixtures/tvdb/login.json");
const TVDB_EXTENDED: &str = include_str!("../../../fixtures/tvdb/series_extended.json");
const TVDB_EPISODES: &str = include_str!("../../../fixtures/tvdb/episodes_default.json");

/// The fixture show: TVDB id 9001, TMDB id 8001 (via TVDB `remoteIds`).
async fn tvdb_show(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json_body(TVDB_EXTENDED, 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .respond_with(json_body(TVDB_EPISODES, 200))
        .mount(server)
        .await;
}

fn add_body(lib: &Library) -> Value {
    json!({ "tmdbId": 1001, "rootFolderId": lib.root })
}

async fn add_in(lib: &Library, tmdb_id: i64, root_folder_id: i64, option: &str) -> Value {
    let mut body = json!({ "tmdbId": tmdb_id, "rootFolderId": root_folder_id });
    body["monitorOption"] = option.into();
    let (status, reply) = lib.app.owner(Method::POST, SHOWS, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply
}

async fn add(lib: &Library, option: &str) -> Value {
    add_in(lib, 1001, lib.root, option).await
}

async fn seed_show_in_root(
    db: &db::DatabaseConnection,
    root: i32,
    id: i32,
    folder_name: &str,
) -> i32 {
    shows::ActiveModel {
        tvdb_id: Set(Some(id)),
        tmdb_id: Set(Some(id)),
        metadata_provider: Set("tmdb".into()),
        title: Set(format!("Seed {id}")),
        sort_title: Set(format!("seed {id}")),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set(folder_name.into()),
        root_folder_id: Set(root),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

fn monitored_flags(show: &Value) -> Vec<(i32, i32, bool)> {
    let mut flags = Vec::new();
    for season in show["seasons"].as_array().unwrap() {
        for episode in season["episodes"].as_array().unwrap() {
            flags.push((
                season["seasonNumber"].as_i64().unwrap() as i32,
                episode["episodeNumber"].as_i64().unwrap() as i32,
                episode["monitored"].as_bool().unwrap(),
            ));
        }
    }
    flags
}

fn season_monitored(show: &Value, number: i64) -> bool {
    show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == number)
        .unwrap()["monitored"]
        .as_bool()
        .unwrap()
}

#[tokio::test]
async fn adding_a_show_fetches_metadata_and_names_the_folder() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let show = add(&lib, "all").await;
    assert_eq!(show["title"], "Test Show 1001");
    assert_eq!(show["sortTitle"], "test show 1001");
    assert_eq!(show["year"], 2020);
    assert_eq!(show["imdbId"], "tt1001001");
    assert_eq!(show["tmdbId"], 1001);
    assert_eq!(show["tvdbId"], 3001);
    assert_eq!(show["folderName"], "Test Show 1001");
    assert_eq!(show["seasonFolder"], true);
    assert_eq!(show["status"], "continuing");
    assert_eq!(show["seriesType"], "standard");
    assert_eq!(show["network"], "Test Network");
    assert_eq!(show["monitored"], true);
    assert_eq!(show["monitorNewItems"], "all");
    assert_eq!(
        show["aliases"],
        json!([{ "title": "Test Show 1001 Romaji", "source": "metadata" }])
    );
    assert_eq!(show["seasons"].as_array().unwrap().len(), 3);
    // Adding creates nothing on disk.
    assert_eq!(std::fs::read_dir(lib.dir.path()).unwrap().count(), 0);

    let (status, listed) = lib.app.owner(Method::GET, SHOWS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["title"], "Test Show 1001");
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/999"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn adding_a_show_stores_series_type_and_season_folder() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let mut body = add_body(&lib);
    body["seriesType"] = json!("anime");
    body["seasonFolder"] = json!(false);

    let (status, show) = lib.app.owner(Method::POST, SHOWS, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["seriesType"], "anime");
    assert_eq!(show["seasonFolder"], false);

    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["seriesType"], "anime");
    assert_eq!(one["seasonFolder"], false);
}

#[tokio::test]
async fn adding_an_anime_show_without_a_type_uses_the_proposed_type() {
    let server = MockServer::start().await;
    tmdb_anime_show(&server).await;
    let lib = library(&server).await;

    let (status, show) = lib
        .app
        .owner(Method::POST, SHOWS, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["seriesType"], "anime");
}

#[tokio::test]
async fn adding_an_anime_show_stores_the_type_the_user_chose() {
    let server = MockServer::start().await;
    tmdb_anime_show(&server).await;
    let lib = library(&server).await;
    let mut body = add_body(&lib);
    body["seriesType"] = json!("daily");

    let (status, show) = lib.app.owner(Method::POST, SHOWS, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["seriesType"], "daily");
}

#[tokio::test]
async fn monitor_option_all_monitors_everything_but_specials() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let show = add(&lib, "all").await;
    assert!(!season_monitored(&show, 0));
    assert!(season_monitored(&show, 1));
    assert!(season_monitored(&show, 2));
    assert_eq!(
        monitored_flags(&show),
        vec![
            (0, 1, false),
            (1, 1, true),
            (1, 2, true),
            (1, 3, true),
            (2, 1, true),
        ]
    );
}

#[tokio::test]
async fn monitor_option_future_monitors_only_unaired() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let show = add(&lib, "future").await;
    assert!(!season_monitored(&show, 0));
    assert!(season_monitored(&show, 1));
    assert!(season_monitored(&show, 2));
    assert_eq!(
        monitored_flags(&show),
        vec![
            (0, 1, false),
            (1, 1, false),
            (1, 2, true),
            (1, 3, true),
            (2, 1, false),
        ]
    );
}

#[tokio::test]
async fn monitor_option_missing_monitors_episodes_without_files() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    // No episode has a file on add, so future and undated episodes are
    // monitored too; the specials never are.
    let show = add(&lib, "missing").await;
    assert!(!season_monitored(&show, 0));
    assert!(season_monitored(&show, 1));
    assert!(season_monitored(&show, 2));
    assert_eq!(
        monitored_flags(&show),
        vec![
            (0, 1, false),
            (1, 1, true),
            (1, 2, true),
            (1, 3, true),
            (2, 1, true),
        ]
    );
}

#[tokio::test]
async fn monitor_option_none_monitors_nothing() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let show = add(&lib, "none").await;
    assert!(!season_monitored(&show, 0));
    assert!(!season_monitored(&show, 1));
    assert!(!season_monitored(&show, 2));
    assert!(monitored_flags(&show).iter().all(|&(_, _, m)| !m));
}

#[tokio::test]
async fn add_rejects_bad_input_without_calling_tmdb() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(&show_details().to_string(), 200))
        .expect(0)
        .mount(&server)
        .await;
    let lib = library(&server).await;

    for (field, change) in [
        ("rootFolderId", json!({ "rootFolderId": 9999 })),
        ("monitorOption", json!({ "monitorOption": "sometimes" })),
        ("monitorNewItems", json!({ "monitorNewItems": "sometimes" })),
        ("seriesType", json!({ "seriesType": "miniseries" })),
    ] {
        let mut request = add_body(&lib);
        request
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let (status, reply) = lib.app.owner(Method::POST, SHOWS, Some(request)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
}

#[tokio::test]
async fn adding_a_show_twice_is_a_409() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;

    // The duplicate is rejected before TMDB is called again.
    let (status, reply) = lib
        .app
        .owner(Method::POST, SHOWS, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "show_exists");
    assert_eq!(show["tmdbId"], 1001);
}

#[tokio::test]
async fn search_on_add_skips_unmonitored_shows_and_unaired_episodes() {
    let _serial = SEARCH_ON_ADD.lock().await;
    for (monitored, monitor_option) in [(false, "all"), (true, "future")] {
        let server = MockServer::start().await;
        tmdb_show(&server).await;
        let lib = library(&server).await;
        let indexer = MockServer::start().await;
        mount_empty_tv_indexer(&indexer).await;
        lib.app.add_indexer(&indexer).await;
        db::settings::set_i64(
            &lib.app.state.db,
            api::missing_search::MISSING_SEARCH_LIMIT_KEY,
            1,
        )
        .await
        .unwrap();

        let (status, show) = lib
            .app
            .owner(
                Method::POST,
                SHOWS,
                Some(json!({
                    "tmdbId": 1001,
                    "rootFolderId": lib.root,
                    "monitored": monitored,
                    "monitorOption": monitor_option,
                    "searchOnAdd": true,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{show}");
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !search_reached_indexer(&indexer).await,
            "search ran for monitored={monitored} monitorOption={monitor_option}"
        );
    }
}

#[tokio::test]
async fn search_on_add_searches_monitored_aired_episodes_and_respects_the_run_limit() {
    let _serial = SEARCH_ON_ADD.lock().await;
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let indexer = MockServer::start().await;
    mount_empty_tv_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    db::settings::set_i64(&lib.app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &lib.app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "monitored": true,
                "monitorOption": "all",
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !search_reached_indexer(&indexer).await {
        assert!(
            Instant::now() < deadline,
            "search on add did not reach the indexer"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    let requests: Vec<_> = indexer
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=tvsearch"))
        })
        .collect();
    assert_eq!(
        requests.len(),
        1,
        "the run limit must stop the search after one episode"
    );
    let show_id = show["id"].as_i64().unwrap() as i32;
    let episodes = db::shows::episodes_of(&lib.app.state.db, show_id)
        .await
        .unwrap();
    assert!(
        episodes
            .iter()
            .any(|episode| episode.last_search_at.is_some()),
        "an attempted search records its last_search_at"
    );
    let params: Vec<(String, String)> = requests[0]
        .url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(param("season"), Some("1"), "{params:?}");
    assert_eq!(param("ep"), Some("1"), "{params:?}");
}

#[tokio::test]
async fn search_on_add_does_not_start_after_shutdown() {
    let _serial = SEARCH_ON_ADD.lock().await;
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let indexer = MockServer::start().await;
    mount_empty_tv_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    lib.app.state.shutdown.cancel();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "monitored": true,
                "monitorOption": "all",
                "searchOnAdd": true,
            })),
        )
        .await;

    assert_eq!(status, StatusCode::CREATED, "{reply}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!search_reached_indexer(&indexer).await);
}

#[tokio::test]
async fn search_on_add_needs_search_run_in_the_show_library() {
    let _serial = SEARCH_ON_ADD.lock().await;
    for (email, scoped_elsewhere) in [
        ("show-adder@example.com", false),
        ("show-elsewhere@example.com", true),
    ] {
        let server = MockServer::start().await;
        tmdb_show(&server).await;
        let lib = library(&server).await;
        let indexer = MockServer::start().await;
        mount_empty_tv_indexer(&indexer).await;
        lib.app.add_indexer(&indexer).await;
        db::settings::set_i64(
            &lib.app.state.db,
            api::missing_search::MISSING_SEARCH_LIMIT_KEY,
            1,
        )
        .await
        .unwrap();
        let (user_id, cookie, _) = lib.app.member(email, &["library:add"]).await;
        if scoped_elsewhere {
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
        let (status, _, show) = lib
            .app
            .send(
                Method::POST,
                SHOWS,
                Some(&cookie),
                Some(json!({
                    "tmdbId": 1001,
                    "rootFolderId": lib.root,
                    "monitored": true,
                    "searchOnAdd": true,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{show}");
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !search_reached_indexer(&indexer).await,
            "a search ran without `search:run` in the show's library ({email})"
        );
    }

    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let indexer = MockServer::start().await;
    mount_empty_tv_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    db::settings::set_i64(
        &lib.app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();
    let (_, cookie, _) = lib
        .app
        .member("show-searcher@example.com", &["library:add", "search:run"])
        .await;
    let (status, _, show) = lib
        .app
        .send(
            Method::POST,
            SHOWS,
            Some(&cookie),
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "monitored": true,
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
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
    let _serial = SEARCH_ON_ADD.lock().await;
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let indexer = MockServer::start().await;
    mount_empty_tv_indexer(&indexer).await;
    lib.app.add_indexer(&indexer).await;
    db::settings::set_bool(&lib.app.state.db, "automation.paused", true)
        .await
        .unwrap();
    db::settings::set_i64(
        &lib.app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "monitored": true,
                "searchOnAdd": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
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
async fn patching_a_season_cascades_to_its_episodes() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let id = show["id"].as_i64().unwrap();

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{id}/seasons/1"),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert!(!season_monitored(&patched, 1));
    assert!(season_monitored(&patched, 2));
    for (season, _, monitored) in monitored_flags(&patched) {
        if season == 1 {
            assert!(!monitored, "season 1 episodes follow the season");
        } else if season == 2 {
            assert!(monitored, "other seasons stay");
        }
    }

    let (status, _) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{id}/seasons/9"),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn patching_an_episode_changes_only_that_episode() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let id = show["id"].as_i64().unwrap();
    let episode_id = show["seasons"][1]["episodes"][0]["id"].clone();

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{id}/episodes/{episode_id}"),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert!(season_monitored(&patched, 1), "the season flag stays");
    let only = monitored_flags(&patched)
        .into_iter()
        .filter(|&(_, _, m)| !m)
        .collect::<Vec<_>>();
    assert_eq!(only.len(), 2, "the special plus the patched episode");
    assert!(only.contains(&(1, 1, false)));

    let (status, _) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{id}/episodes/999999"),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn patching_a_show_changes_monitored_series_type_and_season_folder() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let path = format!("{SHOWS}/{}", show["id"]);

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "monitored": false,
                "seriesType": "daily",
                "seasonFolder": false,
                "monitorNewItems": "none"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["monitored"], false);
    assert_eq!(patched["seriesType"], "daily");
    assert_eq!(patched["seasonFolder"], false);
    assert_eq!(patched["monitorNewItems"], "none");

    for body in [
        json!({ "monitorNewItems": "sometimes" }),
        json!({ "seriesType": "sometimes" }),
    ] {
        let (status, reply) = lib.app.owner(Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    }
    let (status, _) = lib
        .app
        .owner(Method::PATCH, &format!("{SHOWS}/999"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn changing_series_type_keeps_episode_file_path_and_bytes() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode_id = season_one_episode(&show, 0);
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (fid, folder) = with_episode_file(&lib, &show, relative, &[episode_id], 3, true).await;
    let path = folder.join(relative);
    let bytes = std::fs::read(&path).unwrap();

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{show_id}"),
            Some(json!({ "seriesType": "anime" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["seriesType"], "anime");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, fid as i32)
            .await
            .unwrap()
            .unwrap()
            .relative_path,
        relative
    );

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-edit",
            Some(json!({ "ids": [show_id], "seriesType": "daily" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["seriesType"], "daily");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, fid as i32)
            .await
            .unwrap()
            .unwrap()
            .relative_path,
        relative
    );
    assert!(path.exists());
}

#[tokio::test]
async fn deleting_a_show_removes_it() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let path = format!("{SHOWS}/{}", show["id"]);

    let (status, _) = lib.app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib.app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_show_does_not_remove_the_torrent() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode = season_one_episode(&show, 0);
    let (_, folder) = with_episode_file(
        &lib,
        &show,
        "Season 1/Test.Show.S01E01.mkv",
        &[episode],
        3,
        true,
    )
    .await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = add_qb_client(&lib, &qb).await;
    seed_imported_show_download(&lib, &show, client_id, &"e".repeat(40)).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{show_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.exists());
    assert!(qb.received_requests().await.unwrap_or_default().is_empty());
    qb.verify().await;
}

#[tokio::test]
async fn deleting_an_episode_file_does_not_remove_the_torrent() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode = season_one_episode(&show, 0);
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (fid, folder) = with_episode_file(&lib, &show, relative, &[episode], 3, true).await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = add_qb_client(&lib, &qb).await;
    seed_imported_show_download(&lib, &show, client_id, &"f".repeat(40)).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{show_id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.join(relative).exists());
    assert!(qb.received_requests().await.unwrap_or_default().is_empty());
    qb.verify().await;
}

#[tokio::test]
async fn deleting_a_show_with_an_active_download_is_a_409_and_lists_it() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap() as i32;
    let episode_id = show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap()["episodes"][0]["id"]
        .as_i64()
        .unwrap() as i32;
    let folder = lib.dir.path().join(show["folderName"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ep.mkv"), b"video").unwrap();
    let download = db::downloads::create_for_show(
        &lib.app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-show".into(),
            release_title: "Test.Show.S01E01.1080p.WEB-DL-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    let path = format!("{SHOWS}/{show_id}");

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
        detail.contains("Test.Show.S01E01.1080p.WEB-DL-GRP"),
        "{detail}"
    );
    assert!(detail.contains("queued"), "{detail}");
    // Nothing changed: the show, its download row and its folder survive,
    // and the exclusion is not recorded on a refused delete.
    let (status, _) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(folder.join("ep.mkv").exists());
    assert!(
        !db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1001), Some(3001))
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
async fn imported_and_failed_download_rows_do_not_block_a_show_delete() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap() as i32;
    let episode_id = show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap()["episodes"][0]["id"]
        .as_i64()
        .unwrap() as i32;
    let mut finished = Vec::new();
    for (client_id, state) in [("done-show", "imported"), ("failed-show", "failed")] {
        let row = db::downloads::create_for_show(
            &lib.app.state.db,
            db::downloads::NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: vec![episode_id],
                indexer_id: None,
                download_client_id: None,
                client_download_id: client_id.into(),
                release_title: format!("Test.Show.S01E01.1080p.{state}"),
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
        .owner(Method::DELETE, &format!("{SHOWS}/{show_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    for row in finished {
        assert!(
            db::downloads::find(&lib.app.state.db, row)
                .await
                .unwrap()
                .is_none(),
            "final download row {row} went with the show"
        );
    }
}

#[tokio::test]
async fn deleting_a_show_with_files_with_a_bin_works_when_the_folder_is_already_gone() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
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
            &format!("{SHOWS}/{}?deleteFiles=true", show["id"]),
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
        .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_show_with_files_fails_when_the_root_folder_is_missing() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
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
            &format!("{SHOWS}/{}?deleteFiles=true", show["id"]),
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
        .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK, "the show must survive");
    assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
}

#[tokio::test]
async fn deleting_a_show_with_files_refuses_an_empty_root_when_the_folder_is_gone() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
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
                &format!("{SHOWS}/{}?deleteFiles=true", show["id"]),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("is empty"), "{detail}");
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
            .await;
        assert_eq!(status, StatusCode::OK, "the show must survive");
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn a_failed_show_folder_discard_deletes_nothing_and_says_so() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let folder = lib.dir.path().join(show["folderName"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ep.mkv"), b"video").unwrap();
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
            &format!("{SHOWS}/{}?deleteFiles=true", show["id"]),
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
        .owner(Method::GET, &format!("{SHOWS}/{}", show["id"]), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(folder.join("ep.mkv").exists());
}

#[tokio::test]
async fn changes_are_audited() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    lib.app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{}", show["id"]),
            Some(json!({ "monitored": false })),
        )
        .await;
    let (_, audit) = lib.app.owner(Method::GET, "/api/v1/audit-log", None).await;
    let text = audit.to_string();
    assert!(
        text.contains("show.created") && text.contains("show.updated"),
        "{text}"
    );
}

#[tokio::test]
async fn scoped_member_sees_only_own_library_shows() {
    let server = MockServer::start().await;
    tmdb_show_for(&server, 1001).await;
    tmdb_show_for(&server, 1002).await;
    let lib = library(&server).await;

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
    let (status, kids_rf) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": kids_dir.path().to_str().unwrap(),
                "libraryId": kids_lib_id,
                "mediaKind": "show"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_rf}");
    let kids_root = kids_rf["id"].as_i64().unwrap();

    let show_a = add_in(&lib, 1001, lib.root, "all").await;
    let show_b = add_in(&lib, 1002, kids_root, "all").await;
    let episode_a = show_a["seasons"][1]["episodes"][0]["id"].clone();
    let episode_b = show_b["seasons"][1]["episodes"][0]["id"].as_i64().unwrap();
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (file_a, folder_a) = with_episode_file(
        &lib,
        &show_a,
        relative,
        &[episode_a.as_i64().unwrap()],
        3,
        true,
    )
    .await;
    let (file_b, folder_b) = with_episode_file_at(
        kids_dir.path(),
        &lib,
        &show_b,
        relative,
        &[episode_b],
        3,
        true,
    )
    .await;

    let (status, role) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/roles",
            Some(json!({
                "name": "Kids Manager",
                "permissions": ["library:read", "library:edit", "library:delete"],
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
                "name": "kid",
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

    // Lists show only the own library.
    let (status, _, listed) = lib.app.send(Method::GET, SHOWS, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<i64> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|show| show["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![show_b["id"].as_i64().unwrap()]);

    // Direct access to the other library is 404, never 403.
    let path_a = format!("{SHOWS}/{}", show_a["id"]);
    for (method, uri, body) in [
        (Method::GET, path_a.clone(), None),
        (
            Method::PATCH,
            path_a.clone(),
            Some(json!({ "monitored": false })),
        ),
        (Method::DELETE, path_a.clone(), None),
        (
            Method::PATCH,
            format!("{path_a}/seasons/1"),
            Some(json!({ "monitored": false })),
        ),
        (Method::GET, format!("{path_a}/files"), None),
        (
            Method::PATCH,
            format!("{path_a}/files/{file_a}"),
            Some(json!({ "qualityId": 7 })),
        ),
        (Method::DELETE, format!("{path_a}/files/{file_a}"), None),
    ] {
        let (status, _, _) = lib
            .app
            .send(method.clone(), &uri, Some(&cookie), body)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
    }

    // An episode of show A under show B's path is 404 too.
    let (status, _, _) = lib
        .app
        .send(
            Method::PATCH,
            &format!("{SHOWS}/{}/episodes/{episode_a}", show_b["id"]),
            Some(&cookie),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The own library still works, including reading, re-grading and
    // deleting its episode files.
    let (status, _, _) = lib
        .app
        .send(
            Method::PATCH,
            &format!("{SHOWS}/{}/seasons/1", show_b["id"]),
            Some(&cookie),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let files_b = format!("{SHOWS}/{}/files", show_b["id"]);
    let (status, _, files) = lib
        .app
        .send(Method::GET, &files_b, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert_eq!(files[0]["id"], file_b);
    let (status, _, reply) = lib
        .app
        .send(
            Method::PATCH,
            &format!("{files_b}/{file_b}"),
            Some(&cookie),
            Some(json!({ "qualityId": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["qualityId"], 7);
    let (status, _, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{files_b}/{file_b}"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder_b.join(relative).exists());
    assert!(
        folder_a.join(relative).exists(),
        "another library's file stays"
    );
    assert!(
        db::shows::find_file(
            &lib.app.state.db,
            show_a["id"].as_i64().unwrap() as i32,
            file_a as i32
        )
        .await
        .unwrap()
        .is_some()
    );
}

#[tokio::test]
async fn every_route_needs_its_library_permission() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let path = format!("{SHOWS}/{}", show["id"]);
    let episode_id = show["seasons"][1]["episodes"][0]["id"].clone();
    let (_, reader, _) = lib.app.member("read@example.com", &["library:read"]).await;
    let (_, adder, _) = lib.app.member("add@example.com", &["library:add"]).await;
    let (_, editor, _) = lib.app.member("edit@example.com", &["library:edit"]).await;
    let (_, deleter, _) = lib.app.member("del@example.com", &["library:delete"]).await;

    let cases: Vec<(Method, String, Option<Value>, &str, &str)> = vec![
        (Method::GET, SHOWS.into(), None, "library:read", &reader),
        (Method::GET, path.clone(), None, "library:read", &reader),
        (
            Method::POST,
            SHOWS.into(),
            Some(add_body(&lib)),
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
            Method::PATCH,
            format!("{path}/seasons/1"),
            Some(json!({ "monitored": true })),
            "library:edit",
            &editor,
        ),
        (
            Method::PATCH,
            format!("{path}/episodes/{episode_id}"),
            Some(json!({ "monitored": true })),
            "library:edit",
            &editor,
        ),
        (
            Method::DELETE,
            path.clone(),
            None,
            "library:delete",
            &deleter,
        ),
        (
            Method::GET,
            format!("{path}/files"),
            None,
            "library:read",
            &reader,
        ),
        (
            Method::PATCH,
            format!("{path}/files/1"),
            Some(json!({ "qualityId": 7 })),
            "library:edit",
            &editor,
        ),
        (
            Method::DELETE,
            format!("{path}/files/1"),
            None,
            "library:delete",
            &deleter,
        ),
        (
            Method::POST,
            format!("{path}/aliases"),
            Some(json!({ "title": "Permission Check" })),
            "library:edit",
            &editor,
        ),
        (
            Method::DELETE,
            format!("{path}/aliases/Permission%20Check"),
            None,
            "library:edit",
            &editor,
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
async fn show_aliases_can_be_added_and_removed() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let id = show["id"].as_i64().unwrap();
    let (_, editor, _) = lib.app.member("alias@example.com", &["library:edit"]).await;
    let (_, reader, _) = lib
        .app
        .member("alias-read@example.com", &["library:read"])
        .await;

    // Adding stores the alias and the user must hold library:edit.
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&reader),
            Some(json!({ "title": "Sousou no Frieren" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    let (status, _, added) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "Sousou no Frieren" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    assert!(
        added["aliases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|alias| alias["title"] == "Sousou no Frieren" && alias["source"] == "user")
    );

    // A duplicate is refused.
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "Sousou no Frieren" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "alias_taken");

    // Removing by path and by body both work; a missing alias is 404.
    let (status, _, _) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{SHOWS}/{id}/aliases/Sousou%20no%20Frieren"),
            Some(&editor),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{SHOWS}/{id}/aliases/Sousou%20no%20Frieren"),
            Some(&editor),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "By Body" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "By Body" })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "By Query" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{SHOWS}/{id}/aliases?title=By%20Query"),
            Some(&editor),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The undocumented `alias` query key is not a fallback any more.
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "By Alias" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("{SHOWS}/{id}/aliases?alias=By%20Alias"),
            Some(&editor),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    // Empty titles are rejected.
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("{SHOWS}/{id}/aliases"),
            Some(&editor),
            Some(json!({ "title": "   " })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn adding_by_tmdb_id_records_tmdb_provider() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let show = add(&lib, "all").await;
    assert_eq!(show["tmdbId"], 1001);
    assert_eq!(show["tvdbId"], 3001);
    let stored = db::shows::find_by_tmdb_id(&lib.app.state.db, 1001)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.metadata_provider, "tmdb");
    assert_eq!(stored.tvdb_id, Some(3001));
}

#[tokio::test]
async fn adding_by_tvdb_id_only_stores_both_ids() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    tvdb_show(&tvdb).await;
    let lib = library_with_tvdb(&tmdb, &tvdb).await;

    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({ "tvdbId": 9001, "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["title"], "Harbour Lights");
    assert_eq!(show["tvdbId"], 9001);
    // The TVDB answer carries the TMDB id in its remote ids.
    assert_eq!(show["tmdbId"], 8001);
    assert_eq!(show["imdbId"], "tt9000001");
    assert_eq!(show["seasons"].as_array().unwrap().len(), 2);

    let stored = db::shows::find_by_tvdb_id(&lib.app.state.db, 9001)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.metadata_provider, "tvdb");
    assert_eq!(stored.tvdb_id, Some(9001));
    assert_eq!(stored.tmdb_id, Some(8001));
    let episodes = db::shows::episodes_of(&lib.app.state.db, stored.id)
        .await
        .unwrap();
    assert_eq!(episodes[0].tvdb_id, Some(9101));
}

#[tokio::test]
async fn adding_a_show_refuses_a_movie_root_folder() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    let movie_dir = tempfile::tempdir().unwrap();
    let (status, movie_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": movie_dir.path().to_str().unwrap(),
                "mediaKind": "movie",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie_root}");

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({ "tmdbId": 1001, "rootFolderId": movie_root["id"] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "rootFolderId");
    assert!(db::shows::list(&lib.app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn adding_a_show_without_any_id_is_422() {
    let server = MockServer::start().await;
    let lib = library(&server).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation");
    assert_eq!(reply["errors"][0]["field"], "tmdbId");
    assert!(
        reply["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("one of `tmdbId` or `tvdbId` is required")
    );
}

#[tokio::test]
async fn adding_a_show_with_a_duplicate_tvdb_id_is_409() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    tvdb_show(&tvdb).await;
    let lib = library_with_tvdb(&tmdb, &tvdb).await;
    let body = json!({ "tvdbId": 9001, "rootFolderId": lib.root });

    let (status, show) = lib.app.owner(Method::POST, SHOWS, Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{show}");

    let (status, reply) = lib.app.owner(Method::POST, SHOWS, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "show_exists");
}

#[tokio::test]
async fn adding_a_show_by_tvdb_id_needs_library_add() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    let lib = library_with_tvdb(&tmdb, &tvdb).await;
    let (_, reader, _) = lib
        .app
        .member("shows-reader@example.com", &["library:read"])
        .await;

    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            SHOWS,
            Some(&reader),
            Some(json!({ "tvdbId": 9001, "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "library:add");
}

#[tokio::test]
async fn show_profiles_attach_move_primary_and_detach_by_the_movie_rules() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    // A second show-kind profile beside the seeded default (`Any`).
    let mine = db::profiles::create(
        &lib.app.state.db,
        db::profiles::Values {
            name: "Mine".into(),
            media_kind: "show".into(),
            upgrade_allowed: true,
            cutoff_quality_id: 7,
            items: json!([{ "type": "quality", "qualityId": 7, "allowed": true }]),
            language: "any".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap();
    let any_show = db::profiles::list_for_kind(&lib.app.state.db, "show")
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .unwrap();

    let (status, tag) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{tag}");

    // Create with the named profile primary and a tag attached.
    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "qualityProfileIds": [mine.id],
                "tags": [tag["id"]],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    let id = show["id"].as_i64().unwrap();
    assert_eq!(show["tags"], json!([tag["id"]]));
    assert_eq!(show["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(show["profiles"][0]["qualityProfileId"], mine.id);
    assert_eq!(show["profiles"][0]["isPrimary"], true);
    let mine_link = show["profiles"][0]["id"].as_i64().unwrap();

    // A movie profile id cannot be named for a show.
    let movie_profile = db::profiles::list(&lib.app.state.db)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1002,
                "rootFolderId": lib.root,
                "qualityProfileIds": [movie_profile.id],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "qualityProfileIds");

    // Attach the seeded default as a second, non-primary profile.
    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            &format!("{SHOWS}/{id}/profiles"),
            Some(json!({ "qualityProfileId": any_show.id })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["profiles"].as_array().unwrap().len(), 2);
    let any_link = show["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|link| link["qualityProfileId"] == any_show.id)
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // Attaching it again conflicts.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{SHOWS}/{id}/profiles"),
            Some(json!({ "qualityProfileId": any_show.id })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "profile_taken");

    // The primary profile cannot be removed while another exists.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{id}/profiles/{mine_link}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "primary_profile");

    // Make the default primary through the show patch, then remove the old one.
    let (status, show) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{id}"),
            Some(json!({ "primaryProfileId": any_link })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{show}");
    assert_eq!(show["profiles"][0]["id"], any_link);
    assert_eq!(show["profiles"][0]["isPrimary"], true);

    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{id}/profiles/{mine_link}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The last profile never comes off.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{id}/profiles/{any_link}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "last_profile");
}

#[tokio::test]
async fn detaching_a_show_profile_with_an_active_download_is_a_409_and_keeps_it() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let mine = db::profiles::create(
        &lib.app.state.db,
        db::profiles::Values {
            name: "Mine".into(),
            media_kind: "show".into(),
            upgrade_allowed: true,
            cutoff_quality_id: 7,
            items: json!([{ "type": "quality", "qualityId": 7, "allowed": true }]),
            language: "any".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap();
    let show = add(&lib, "all").await;
    let id = show["id"].as_i64().unwrap() as i32;
    let path = format!("{SHOWS}/{id}");
    let episode_id = show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap()["episodes"][0]["id"]
        .as_i64()
        .unwrap() as i32;
    let (status, with_profile) = lib
        .app
        .owner(
            Method::POST,
            &format!("{path}/profiles"),
            Some(json!({ "qualityProfileId": mine.id })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{with_profile}");
    let secondary = with_profile["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["qualityProfileId"] == mine.id)
        .unwrap()["id"]
        .as_i64()
        .unwrap() as i32;
    let mut finished = Vec::new();
    for state in ["imported", "failed"] {
        let row = db::downloads::create_for_show(
            &lib.app.state.db,
            db::downloads::NewShowDownload {
                show_id: id,
                show_profile_id: Some(secondary),
                episode_ids: vec![episode_id],
                indexer_id: None,
                download_client_id: None,
                client_download_id: format!("done-{state}"),
                release_title: format!("Test.Show.S01E01.1080p.WEB-DL-{state}"),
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
    let download = db::downloads::create_for_show(
        &lib.app.state.db,
        db::downloads::NewShowDownload {
            show_id: id,
            show_profile_id: Some(secondary),
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-hash".into(),
            release_title: "Test.Show.S01E01.1080p.WEB-DL-GRP".into(),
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
    assert!(
        detail.contains("Test.Show.S01E01.1080p.WEB-DL-GRP"),
        "{detail}"
    );
    assert!(detail.contains("downloading"), "{detail}");

    // Nothing changed: the profile stays attached, every download stays
    // linked and no audit event is recorded.
    let (status, stored) = lib.app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored["profiles"].as_array().unwrap().len(), 2);
    assert!(
        stored["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|profile| profile["id"] == secondary)
    );
    for (row_id, _) in finished
        .iter()
        .copied()
        .chain([(download.id, "downloading")])
    {
        let row = db::downloads::find(&lib.app.state.db, row_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.show_profile_id, Some(secondary));
    }
    let (_, log) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=show.profile_removed",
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
        assert_eq!(row.show_profile_id, None);
        assert_eq!(row.state, state);
    }
}

#[tokio::test]
async fn root_folders_carry_a_media_kind() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": dir.path().to_str().unwrap(),
                "mediaKind": "show",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["mediaKind"], "show");

    let other = tempfile::tempdir().unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": other.path().to_str().unwrap(),
                "mediaKind": "book",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "mediaKind");
}

#[tokio::test]
async fn a_show_can_be_added_without_season_folders_and_patched_back() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let (status, show) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "seasonFolder": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show}");
    assert_eq!(show["seasonFolder"], false);
    assert_eq!(show["folderName"], "Test Show 1001");

    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{}", show["id"]),
            Some(json!({ "seasonFolder": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["seasonFolder"], true);

    // A patch without the field keeps the stored value.
    let (status, patched) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{}", show["id"]),
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["seasonFolder"], true);
}

#[tokio::test]
async fn adding_a_second_show_with_the_same_folder_is_a_409() {
    let server = MockServer::start().await;
    tmdb_show_named(&server, 1001, "Battlestar Galactica").await;
    tmdb_show_named(&server, 1002, "BATTLESTAR GALACTICA").await;
    let lib = library(&server).await;

    let first = add_in(&lib, 1001, lib.root, "all").await;
    assert_eq!(first["folderName"], "Battlestar Galactica");

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            SHOWS,
            Some(json!({ "tmdbId": 1002, "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "folder_taken");
    assert_eq!(
        reply["title"],
        "Another show or movie in this root folder has the same folder name or a nested folder"
    );
    assert_eq!(db::shows::list(&lib.app.state.db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn adding_a_show_with_a_nested_or_containing_folder_is_a_409() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    // New folder inside an existing show folder.
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "showFolder": "{Series Title}/Nested" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    seed_show_in_root(&lib.app.state.db, lib.root as i32, 9801, "Test Show 1001").await;
    let (status, reply) = lib
        .app
        .owner(Method::POST, SHOWS, Some(add_body(&lib)))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "folder_taken");
    assert_eq!(db::shows::list(&lib.app.state.db).await.unwrap().len(), 1);

    // New folder around an existing nested show folder.
    let second_dir = tempfile::tempdir().unwrap();
    let (status, root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": second_dir.path().to_str().unwrap(),
                "mediaKind": "show",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let root_b = root["id"].as_i64().unwrap() as i32;
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "showFolder": "{Series Title}" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    seed_show_in_root(&lib.app.state.db, root_b, 9802, "Test Show 1001/Nested").await;
    let mut body = add_body(&lib);
    body["rootFolderId"] = json!(root_b);
    let (status, reply) = lib.app.owner(Method::POST, SHOWS, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "folder_taken");
    assert_eq!(db::shows::list(&lib.app.state.db).await.unwrap().len(), 2);
}

#[tokio::test]
async fn deleting_a_show_with_files_keeps_or_removes_a_nested_folder() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let outer_id = seed_show_in_root(&lib.app.state.db, lib.root as i32, 9901, "Outer").await;
    let inner_id = seed_show_in_root(&lib.app.state.db, lib.root as i32, 9902, "Outer/Inner").await;
    let outer_dir = lib.dir.path().join("Outer");
    let inner_dir = outer_dir.join("Inner");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(outer_dir.join("outer.mkv"), b"video").unwrap();
    std::fs::write(inner_dir.join("ep.mkv"), b"video").unwrap();

    // Deleting the outer show keeps the folder that holds the inner one.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{outer_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(inner_dir.join("ep.mkv").exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::shows::find(&lib.app.state.db, inner_id)
            .await
            .unwrap()
            .is_some()
    );

    // Deleting the inner show removes only its own folder.
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{inner_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!inner_dir.exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::shows::find(&lib.app.state.db, inner_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn deleting_a_show_keeps_a_folder_another_show_still_uses() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let first = add(&lib, "all").await;
    let first_id = first["id"].as_i64().unwrap() as i32;
    let folder = lib.dir.path().join(first["folderName"].as_str().unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ep.mkv"), b"video").unwrap();

    // A library created before the clash check could share one folder
    // between two shows, including names that differ only by case.
    let second = shows::ActiveModel {
        tvdb_id: Set(Some(9002)),
        tmdb_id: Set(Some(9002)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Test Show 1001 Remake".into()),
        sort_title: Set("test show 1001 remake".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("TEST SHOW 1001".into()),
        root_folder_id: Set(lib.root as i32),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{first_id}?deleteFiles=true"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(folder.join("ep.mkv").exists(), "the shared folder stays");
    assert!(
        db::shows::find(&lib.app.state.db, first_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db::shows::find(&lib.app.state.db, second.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_show_folder_template_names_a_new_show() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({ "showFolder": "{Series TitleYear}" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let show = add(&lib, "all").await;
    assert_eq!(show["folderName"], "Test Show 1001 (2020)");
}

/// The show folder with one episode file on disk, linked to `episode_ids`.
async fn with_episode_file(
    lib: &Library,
    show: &Value,
    relative: &str,
    episode_ids: &[i64],
    quality_id: i32,
    managed: bool,
) -> (i64, std::path::PathBuf) {
    with_episode_file_at(
        lib.dir.path(),
        lib,
        show,
        relative,
        episode_ids,
        quality_id,
        managed,
    )
    .await
}

/// Like [`with_episode_file`], under an explicit root folder directory.
async fn with_episode_file_at(
    root: &std::path::Path,
    lib: &Library,
    show: &Value,
    relative: &str,
    episode_ids: &[i64],
    quality_id: i32,
    managed: bool,
) -> (i64, std::path::PathBuf) {
    let folder = root.join(show["folderName"].as_str().unwrap());
    let path = folder.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"video").unwrap();
    let profile = managed.then(|| show["profiles"][0]["id"].as_i64().unwrap() as i32);
    let file = episode_files::ActiveModel {
        show_id: Set(show["id"].as_i64().unwrap() as i32),
        relative_path: Set(relative.into()),
        size: Set(5),
        quality_id: Set(quality_id),
        show_profile_id: Set(profile),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    for episode_id in episode_ids {
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file.id),
            episode_id: Set(*episode_id as i32),
        }
        .insert(&lib.app.state.db)
        .await
        .unwrap();
    }
    (i64::from(file.id), folder)
}

fn open_obligation() -> SeedObligation {
    SeedObligation::new(Some(1.5), Some(172_800), SeedRule::Both).expect("obligation")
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

async fn seed_imported_show_download(
    lib: &Library,
    show: &Value,
    client_id: i32,
    client_download_id: &str,
) {
    let show_id = show["id"].as_i64().unwrap() as i32;
    let profile_id = show["profiles"][0]["id"].as_i64().unwrap() as i32;
    let episode_id = show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap()["episodes"][0]["id"]
        .as_i64()
        .unwrap() as i32;
    db::downloads::create_for_show_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(profile_id),
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: client_download_id.into(),
            release_title: "Test.Show.S01E01.1080p.WEB-DL".into(),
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
}

fn contains_file(dir: &std::path::Path, name: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                contains_file(&path, name)
            } else {
                path.file_name().and_then(|entry| entry.to_str()) == Some(name)
            }
        })
    })
}

fn season_one_episode(show: &Value, index: usize) -> i64 {
    show["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap()["episodes"][index]["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn episode_files_list_regrade_and_delete_as_one_file_per_multi_episode() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let first = season_one_episode(&show, 0);
    let second = season_one_episode(&show, 1);
    let relative = "Season 1/Test.Show.S01E01E02.mkv";
    let (fid, folder) = with_episode_file(&lib, &show, relative, &[first, second], 3, true).await;

    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{show_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files.as_array().unwrap().len(), 1, "{files}");
    assert_eq!(files[0]["id"], fid);
    assert_eq!(files[0]["relativePath"], relative);
    assert_eq!(files[0]["size"], 5);
    assert_eq!(files[0]["qualityId"], 3);
    assert_eq!(files[0]["managed"], true);
    assert_eq!(files[0]["showProfileId"], show["profiles"][0]["id"]);
    assert_eq!(files[0]["episodeIds"], json!([first, second]));

    let patch = format!("{SHOWS}/{show_id}/files/{fid}");
    let (status, reply) = lib
        .app
        .owner(Method::PATCH, &patch, Some(json!({ "qualityId": 7 })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["qualityId"], 7);
    assert_eq!(reply["episodeIds"], json!([first, second]));
    assert_eq!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, fid as i32)
            .await
            .unwrap()
            .unwrap()
            .quality_id,
        7
    );
    for bad in [999, 22] {
        let (status, reply) = lib
            .app
            .owner(Method::PATCH, &patch, Some(json!({ "qualityId": bad })))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], "qualityId", "{reply}");
    }
    let (status, _) = lib
        .app
        .owner(
            Method::PATCH,
            &format!("{SHOWS}/{show_id}/files/9999"),
            Some(json!({ "qualityId": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let sidecar = folder.join("Season 1/Test.Show.S01E01E02.en.srt");
    std::fs::write(&sidecar, "subtitle").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{SHOWS}/{show_id}/subtitles/scan"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["subtitles"].as_array().unwrap().len(), 1, "{reply}");

    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();
    let (status, reply) = lib.app.owner(Method::DELETE, &patch, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!folder.join(relative).exists());
    assert!(!sidecar.exists());
    assert!(folder.exists(), "the show folder stays");
    assert!(
        !folder.join("Season 1").exists(),
        "the emptied season folder is pruned"
    );
    assert!(contains_file(bin.path(), "Test.Show.S01E01E02.mkv"));
    assert!(contains_file(bin.path(), "Test.Show.S01E01E02.en.srt"));

    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{show_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert!(files.as_array().unwrap().is_empty(), "{files}");
    let (status, _) = lib.app.owner(Method::DELETE, &patch, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, subtitles) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{show_id}/subtitles"), None)
        .await;
    assert!(
        subtitles["subtitles"].as_array().unwrap().is_empty(),
        "{subtitles}"
    );

    let (status, history) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/history?event=deleted&showId={show_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["total"], 1, "{history}");
    let item = &history["items"][0];
    assert_eq!(item["event"], "deleted");
    assert_eq!(item["showId"], show_id);
    assert_eq!(item["showTitle"], "Test Show 1001");
    assert_eq!(item["episodeId"], first);
    assert_eq!(item["data"]["relativePath"], relative);
    assert_eq!(item["data"]["episodeIds"], json!([first, second]));

    let (status, _, created) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/me/api-keys",
            Some(&lib.app.owner),
            Some(json!({
                "name": "Compat",
                "permissions": ["library:read", "queue:read"]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let key = created["key"].as_str().unwrap();
    let (status, episodes) = lib
        .app
        .owner(
            Method::GET,
            &format!(
                "/sonarr/api/v3/episode?seriesId={show_id}&includeEpisodeFile=true&apikey={key}"
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{episodes}");
    let episodes = episodes.as_array().unwrap();
    for episode_id in [first, second] {
        let episode = episodes
            .iter()
            .find(|episode| episode["id"] == episode_id)
            .unwrap();
        assert_eq!(episode["hasFile"], false, "{episode}");
        assert!(episode["episodeFile"].is_null(), "{episode}");
    }
    let (status, history) = lib
        .app
        .owner(
            Method::GET,
            &format!("/sonarr/api/v3/history?seriesIds={show_id}&apikey={key}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["totalRecords"], 1, "{history}");
    assert_eq!(
        history["records"][0]["eventType"], "episodeFileDeleted",
        "{history}"
    );
    let (status, filtered) = lib
        .app
        .owner(
            Method::GET,
            &format!("/sonarr/api/v3/history?eventType=5&apikey={key}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["totalRecords"], 1, "{filtered}");
    assert_eq!(
        filtered["records"][0]["eventType"], "episodeFileDeleted",
        "{filtered}"
    );
}

#[tokio::test]
async fn deleting_an_episode_file_outside_the_library_folders_is_refused() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap() as i32;
    let episode_id = season_one_episode(&show, 0);
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("episode.mkv");
    std::fs::write(&file, b"video").unwrap();
    let row = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set(file.to_str().unwrap().to_owned()),
        size: Set(5),
        quality_id: Set(3),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(row.id),
        episode_id: Set(episode_id as i32),
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("{SHOWS}/{show_id}/files/{}", row.id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(file.exists(), "a file outside the library folders stays");
    assert!(
        db::shows::find_file(&lib.app.state.db, show_id, row.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn deleting_an_episode_file_checks_a_subtitle_in_another_library_root() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode_id = season_one_episode(&show, 0);
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (fid, folder) = with_episode_file(&lib, &show, relative, &[episode_id], 3, true).await;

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
                "mediaKind": "show"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_root}");
    let subtitle_file = other_dir.path().join("Episode.en.srt");
    std::fs::write(&subtitle_file, b"subtitle").unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::EpisodeFile(fid as i32),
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
    let (user_id, cookie, _) = lib.app.member("scoped-episode@example.com", &[]).await;
    lib.app
        .add_scoped_role(
            &user_id,
            &["library:read", "library:edit", "library:delete"],
            &[default_lib],
        )
        .await;
    let path = format!("{SHOWS}/{show_id}/files/{fid}");
    let (status, _, reply) = lib
        .app
        .send(Method::DELETE, &path, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    assert!(folder.join(relative).exists(), "the video stays");
    assert!(subtitle_file.exists(), "the subtitle stays");
    assert!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, fid as i32)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        db::subtitles::of_file(
            &lib.app.state.db,
            db::subtitles::Target::EpisodeFile(fid as i32)
        )
        .await
        .unwrap()
        .len(),
        1
    );

    // The owner may delete in both libraries, but the subtitle root is gone.
    std::fs::remove_dir_all(other_dir.path()).unwrap();
    let (status, reply) = lib.app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
    assert!(folder.join(relative).exists(), "the video stays");
    assert!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, fid as i32)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        db::subtitles::of_file(
            &lib.app.state.db,
            db::subtitles::Target::EpisodeFile(fid as i32)
        )
        .await
        .unwrap()
        .len(),
        1
    );
}

#[tokio::test]
async fn concurrent_episode_file_deletes_leave_one_row_and_one_history_entry() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode_id = season_one_episode(&show, 0);
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (fid, folder) = with_episode_file(&lib, &show, relative, &[episode_id], 3, true).await;
    // Both requests race past the disk discard to the row delete.
    std::fs::remove_file(folder.join(relative)).unwrap();
    let path = format!("{SHOWS}/{show_id}/files/{fid}");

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
            &format!("/api/v1/history?event=deleted&showId={show_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["total"], 1, "{history}");
}

#[tokio::test]
async fn episode_files_in_another_library_are_checked_by_list_regrade_and_delete() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let show = add(&lib, "all").await;
    let show_id = show["id"].as_i64().unwrap();
    let episode_id = season_one_episode(&show, 0);
    let relative = "Season 1/Test.Show.S01E01.mkv";
    let (own_fid, _) = with_episode_file(&lib, &show, relative, &[episode_id], 3, true).await;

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
                "mediaKind": "show"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{other_root}");
    let foreign_file = other_dir.path().join("Elsewhere.S01E01.mkv");
    std::fs::write(&foreign_file, b"video").unwrap();
    let foreign = episode_files::ActiveModel {
        show_id: Set(show_id as i32),
        relative_path: Set(foreign_file.to_string_lossy().into_owned()),
        size: Set(5),
        quality_id: Set(3),
        added_at: Set(db::now()),
        show_profile_id: Set(Some(show["profiles"][0]["id"].as_i64().unwrap() as i32)),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(foreign.id),
        episode_id: Set(episode_id as i32),
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let (user_id, cookie, _) = lib.app.member("scoped-files@example.com", &[]).await;
    lib.app
        .add_scoped_role(
            &user_id,
            &["library:read", "library:edit", "library:delete"],
            &[default_lib],
        )
        .await;

    let (status, files) = lib
        .app
        .owner(Method::GET, &format!("{SHOWS}/{show_id}/files"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files.as_array().unwrap().len(), 2, "{files}");

    let (status, _, files) = lib
        .app
        .send(
            Method::GET,
            &format!("{SHOWS}/{show_id}/files"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    let listed = files.as_array().unwrap();
    assert_eq!(listed.len(), 1, "{files}");
    assert_eq!(listed[0]["id"], own_fid);

    let foreign_path = format!("{SHOWS}/{show_id}/files/{}", foreign.id);
    let (status, _, reply) = lib
        .app
        .send(
            Method::PATCH,
            &foreign_path,
            Some(&cookie),
            Some(json!({ "qualityId": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert_eq!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, foreign.id)
            .await
            .unwrap()
            .unwrap()
            .quality_id,
        3
    );

    let (status, _, reply) = lib
        .app
        .send(Method::DELETE, &foreign_path, Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert!(foreign_file.exists());
    assert!(
        db::shows::find_file(&lib.app.state.db, show_id as i32, foreign.id)
            .await
            .unwrap()
            .is_some()
    );

    let (status, reply) = lib
        .app
        .owner(
            Method::PATCH,
            &foreign_path,
            Some(json!({ "qualityId": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["qualityId"], 7);
}
