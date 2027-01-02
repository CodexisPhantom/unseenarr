use std::time::{Duration, Instant};

use api::scheduler::Scheduler;
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use db::import_sources as store;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

/// Signals when a request reaches `DatabaseConnection::begin_with_options`,
/// so a test can release its held write lock at a known point in the handler.
#[derive(Clone)]
struct BeginSignal {
    tx: tokio::sync::mpsc::UnboundedSender<()>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for BeginSignal {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().name() == "begin_with_options" {
            let _ = self.tx.send(());
        }
    }
}

fn begin_watcher() -> (
    impl tracing::Subscriber + Send + Sync + 'static,
    tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let subscriber = tracing_subscriber::registry().with(BeginSignal { tx });
    (subscriber, rx)
}

async fn wait_for_begin(rx: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("the request reached its write transaction")
        .expect("the signal channel stays open");
}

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
}

const SOURCES: &str = "/api/v1/import-sources";
const KEY: &str = "fixture-key-0123456789abcdef";
const COLLECTION: &str = include_str!("../../../fixtures/tmdb/collection_2344.json");

const ROOT_FOLDERS: &str = include_str!("../../../fixtures/radarr/rootfolder.json");
const TAGS: &str = include_str!("../../../fixtures/radarr/tag.json");
const CUSTOM_FORMATS: &str = include_str!("../../../fixtures/radarr/customformat.json");
const PROFILES: &str = include_str!("../../../fixtures/radarr/qualityprofile.json");
const COLLECTIONS: &str = include_str!("../../../fixtures/radarr/collection.json");
const MOVIES: &str = include_str!("../../../fixtures/radarr/movie.json");
const INDEXERS: &str = include_str!("../../../fixtures/radarr/indexer.json");
const DOWNLOAD_CLIENTS: &str = include_str!("../../../fixtures/radarr/downloadclient.json");
const DEFINITIONS: &str = include_str!("../../../fixtures/radarr/qualitydefinition.json");
const PROWLARR_INDEXERS: &str = include_str!("../../../fixtures/prowlarr/indexer.json");

const RESOURCES: [&str; 10] = [
    store::ROOT_FOLDER,
    store::QUALITY_PROFILE,
    store::CUSTOM_FORMAT,
    store::TAG,
    store::COLLECTION,
    store::MOVIE,
    store::MOVIE_PROFILE,
    store::MOVIE_FILE,
    store::INDEXER,
    store::DOWNLOAD_CLIENT,
];

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

/// The bodies of a fake Radarr, one per endpoint the import reads.
struct Fake(Vec<(&'static str, String)>);

impl Fake {
    /// Every endpoint serves its fixture.
    fn new() -> Self {
        Self(vec![
            ("rootfolder", ROOT_FOLDERS.to_owned()),
            ("tag", TAGS.to_owned()),
            ("customformat", CUSTOM_FORMATS.to_owned()),
            ("qualityprofile", PROFILES.to_owned()),
            ("collection", COLLECTIONS.to_owned()),
            ("movie", MOVIES.to_owned()),
            ("indexer", INDEXERS.to_owned()),
            ("downloadclient", DOWNLOAD_CLIENTS.to_owned()),
            ("qualitydefinition", DEFINITIONS.to_owned()),
        ])
    }

    fn with(mut self, endpoint: &str, body: Value) -> Self {
        let slot = self
            .0
            .iter_mut()
            .find(|(name, _)| *name == endpoint)
            .unwrap();
        slot.1 = body.to_string();
        self
    }

    /// Serves the endpoints and expects each to be read `runs` times. Any
    /// request that is not a GET fails the test: the import never writes to
    /// Radarr.
    async fn mount(self, server: &MockServer, runs: u64) {
        for (endpoint, body) in self.0 {
            Mock::given(method("GET"))
                .and(path(format!("/api/v3/{endpoint}")))
                .respond_with(json_body(&body, 200))
                .expect(runs)
                .mount(server)
                .await;
        }
        for verb in ["POST", "PUT", "PATCH", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(server)
                .await;
        }
    }
}

/// An app whose TMDB serves the Matrix collection.
async fn app() -> (App, MockServer) {
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/collection/2344"))
        .respond_with(json_body(COLLECTION, 200))
        .mount(&tmdb)
        .await;
    let app = App::new(&tmdb).await;
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    (app, tmdb)
}

async fn add_source(app: &App, name: &str, radarr: &MockServer, target: Option<i64>) -> i32 {
    let mut body = json!({
        "kind": "radarr", "name": name, "url": radarr.uri(), "apiKey": KEY,
    });
    if let Some(target) = target {
        body["targetQualityProfileId"] = json!(target);
    }
    let (status, source) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    i32::try_from(source["id"].as_i64().unwrap()).unwrap()
}

async fn add_prowlarr_source(app: &App, name: &str, server: &MockServer) -> i32 {
    let body = json!({"kind": "prowlarr", "name": name, "url": server.uri(), "apiKey": KEY});
    let (status, source) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    i32::try_from(source["id"].as_i64().unwrap()).unwrap()
}

async fn mount_prowlarr(server: &MockServer, runs: u64) {
    mount_prowlarr_body(server, runs, PROWLARR_INDEXERS.to_owned()).await;
}

async fn mount_prowlarr_body(server: &MockServer, runs: u64, body: String) {
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(json_body(&body, 200))
        .expect(runs)
        .mount(server)
        .await;
    for verb in ["POST", "PUT", "PATCH", "DELETE"] {
        Mock::given(method(verb))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(server)
            .await;
    }
}

async fn import(app: &App, id: i32, action: &str) -> Value {
    let (status, report) = app
        .owner(Method::POST, &format!("{SOURCES}/{id}/{action}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    report
}

async fn last_import_at(app: &App, id: i32) -> Option<String> {
    store::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == id)
        .unwrap()
        .last_import_at
}

async fn make_key_unreadable(app: &App, id: i32) {
    let other = db::secret::SecretKey::derive("another root secret");
    let foreign = db::secret::encrypt(&other, &db::secret::Secret::new("foreign-key"));
    let current = store::find(&app.state.db, id).await.unwrap().unwrap();
    let mut row: db::entities::import_sources::ActiveModel = current.into();
    row.api_key = Set(foreign);
    row.update(&app.state.db).await.unwrap();
}

/// How many rows of each kind the library has.
async fn rows(app: &App) -> [usize; 5] {
    let db = &app.state.db;
    [
        db::movies::list(db).await.unwrap().len(),
        db::profiles::list(db).await.unwrap().len(),
        db::custom_formats::list(db).await.unwrap().len(),
        db::tags::list(db).await.unwrap().len(),
        db::root_folders::list(db).await.unwrap().len(),
    ]
}

fn created(report: &Value, kind: &str) -> u64 {
    report[kind]["created"].as_u64().unwrap()
}

/// Every kind of resource in a report with its `created` count.
fn all_created(report: &Value) -> Vec<(String, u64)> {
    report
        .as_object()
        .unwrap()
        .iter()
        .filter(|(name, _)| *name != "notes" && *name != "mergedMovies" && *name != "mergedShows")
        .map(|(name, counts)| (name.clone(), counts["created"].as_u64().unwrap()))
        .collect()
}

/// The Matrix as a source reports it, with one file.
fn matrix(profile: &Value, root: &str, file: &str, size: i64) -> Value {
    let mut movie: Value = serde_json::from_str::<Vec<Value>>(MOVIES)
        .unwrap()
        .remove(0);
    movie["collection"] = Value::Null;
    movie["tags"] = json!([]);
    movie["qualityProfileId"] = profile["id"].clone();
    movie["rootFolderPath"] = json!(root);
    movie["path"] = json!(format!("{root}/The Matrix (1999)"));
    movie["folderName"] = json!("The Matrix (1999)");
    movie["movieFile"]["path"] = json!(format!("{root}/The Matrix (1999)/{file}"));
    movie["movieFile"]["relativePath"] = json!(file);
    movie["movieFile"]["size"] = json!(size);
    movie
}

fn fixture_profile(index: usize) -> Value {
    serde_json::from_str::<Vec<Value>>(PROFILES)
        .unwrap()
        .remove(index)
}

/// A source whose only movie is the Matrix in `root`, with `profile`.
fn single(profile: &Value, root: &str, file: &str, size: i64) -> Fake {
    Fake::new()
        .with(
            "rootfolder",
            json!([{ "path": root, "accessible": true, "freeSpace": 1,
                     "unmappedFolders": [], "id": 1 }]),
        )
        .with("qualityprofile", json!([profile]))
        .with("collection", json!([]))
        .with("indexer", json!([]))
        .with("downloadclient", json!([]))
        .with("movie", json!([matrix(profile, root, file, size)]))
}

#[tokio::test]
async fn a_run_imports_an_instance_and_a_second_run_creates_nothing() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let mut clients: Vec<Value> = serde_json::from_str(DOWNLOAD_CLIENTS).unwrap();
    clients[0]["tags"] = json!([2]);
    let mut indexers: Vec<Value> = serde_json::from_str(INDEXERS).unwrap();
    indexers[0]["enableRss"] = json!(false);
    indexers[0]["enableAutomaticSearch"] = json!(true);
    indexers[0]["enableInteractiveSearch"] = json!(true);
    Fake::new()
        .with("indexer", json!(indexers))
        .with("downloadclient", json!(clients))
        .mount(&radarr, 2)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;

    let first = import(&app, id, "run").await;
    let local_tag = |label: &str| {
        let label = label.to_owned();
        let db = app.state.db.clone();
        async move {
            db::tags::list(&db)
                .await
                .unwrap()
                .into_iter()
                .find(|tag| tag.label == label)
                .unwrap()
                .id
        }
    };
    let indexers = db::indexers::list(&app.state.db).await.unwrap();
    assert_eq!(indexers.len(), 1, "{first}");
    assert_eq!(indexers[0].tags, vec![local_tag("4k").await]);
    assert!(
        !indexers[0].model.enabled,
        "imported indexers arrive disabled"
    );
    assert!(!indexers[0].model.enable_rss);
    assert!(indexers[0].model.enable_automatic_search);
    assert!(indexers[0].model.enable_interactive_search);
    assert!(indexers[0].model.api_key.is_empty(), "{first}");
    let clients = db::download_clients::list(&app.state.db).await.unwrap();
    assert_eq!(clients.len(), 1, "{first}");
    assert_eq!(clients[0].tags, vec![local_tag("family").await]);
    assert!(
        !clients[0].model.enabled,
        "imported clients arrive disabled"
    );
    assert!(clients[0].model.password.is_none(), "{first}");
    assert!(clients[0].model.api_key.is_none(), "{first}");
    let notes = first["notes"].to_string();
    assert!(notes.contains("enter the keys"), "{first}");
    assert!(notes.contains("enter it"), "{first}");
    // The fixture carries Radarr priority 1 for this client.
    assert_eq!(clients[0].model.priority, 1, "{first}");
    let counts = all_created(&first);
    for kind in ["rootFolders", "qualityProfiles", "tags", "movies"] {
        assert!(created(&first, kind) > 0, "{kind}: {first}");
    }
    assert!(!db::movies::list(&app.state.db).await.unwrap().is_empty());
    assert!(last_import_at(&app, id).await.is_some());
    let after_first = rows(&app).await;

    let second = import(&app, id, "run").await;
    for (kind, count) in all_created(&second) {
        assert_eq!(count, 0, "{kind} created again: {second}");
    }
    assert_eq!(rows(&app).await, after_first);
    assert!(counts.iter().any(|(_, count)| *count > 0));
}

#[tokio::test]
async fn a_preview_writes_nothing() {
    let (app, tmdb) = app().await;
    let radarr = MockServer::start().await;
    Fake::new().mount(&radarr, 2).await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let before = rows(&app).await;

    let preview = import(&app, id, "preview").await;
    assert!(created(&preview, "movies") > 0, "{preview}");
    assert_eq!(rows(&app).await, before);
    for resource in RESOURCES {
        let mapped = store::map_for(&app.state.db, id, resource).await.unwrap();
        assert!(mapped.is_empty(), "{resource} was mapped");
    }
    assert_eq!(last_import_at(&app, id).await, None);
    assert!(
        tmdb.received_requests().await.unwrap().is_empty(),
        "a preview must not call TMDB for a new collection"
    );

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "movies"), created(&preview, "movies"));
    assert!(rows(&app).await[0] > 0);
    assert!(last_import_at(&app, id).await.is_some());
}

#[tokio::test]
async fn a_radarr_run_and_preview_skip_a_show_root_folder_by_path_and_its_movies() {
    let (app, _tmdb) = app().await;
    let show_root =
        db::root_folders::create_for_kind(&app.state.db, "/movies".into(), db::profiles::SHOW)
            .await
            .unwrap();
    let radarr = MockServer::start().await;
    let profile = fixture_profile(0);
    single(&profile, "/movies", "hd.mkv", 1_000)
        .mount(&radarr, 2)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "rootFolders"), 0, "{preview}");
    assert_eq!(preview["rootFolders"]["skipped"], 1, "{preview}");
    assert_eq!(created(&preview, "movies"), 0, "{preview}");
    assert_eq!(preview["movies"]["skipped"], 1, "{preview}");
    assert!(
        preview["notes"]
            .to_string()
            .contains("Root folder /movies skipped: it is a show root folder."),
        "{preview}"
    );

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "rootFolders"), 0, "{run}");
    assert_eq!(run["rootFolders"]["skipped"], 1, "{run}");
    assert_eq!(created(&run, "movies"), 0, "{run}");
    assert_eq!(run["movies"]["skipped"], 1, "{run}");
    let roots = db::root_folders::list(&app.state.db).await.unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].id, show_root.id);
    assert_eq!(roots[0].media_kind, "show");
    assert!(db::movies::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_radarr_run_and_preview_skip_a_mapped_show_root_folder_and_its_movies() {
    let (app, _tmdb) = app().await;
    let show_root =
        db::root_folders::create_for_kind(&app.state.db, "/shows".into(), db::profiles::SHOW)
            .await
            .unwrap();
    let radarr = MockServer::start().await;
    let profile = fixture_profile(0);
    let fake = single(&profile, "/shows", "hd.mkv", 1_000).with(
        "rootfolder",
        json!([{ "path": "/remote-tv", "accessible": true, "freeSpace": 1,
                 "unmappedFolders": [], "id": 1 }]),
    );
    let id = add_source(&app, "Main", &radarr, None).await;
    store::map_put(&app.state.db, id, store::ROOT_FOLDER, 1, show_root.id)
        .await
        .unwrap();
    fake.mount(&radarr, 2).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "rootFolders"), 0, "{preview}");
    assert_eq!(preview["rootFolders"]["skipped"], 1, "{preview}");
    assert_eq!(created(&preview, "movies"), 0, "{preview}");
    assert_eq!(preview["movies"]["skipped"], 1, "{preview}");
    assert!(
        preview["notes"]
            .to_string()
            .contains("Root folder /remote-tv skipped: it is a show root folder."),
        "{preview}"
    );

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "rootFolders"), 0, "{run}");
    assert_eq!(run["rootFolders"]["skipped"], 1, "{run}");
    assert_eq!(created(&run, "movies"), 0, "{run}");
    assert_eq!(run["movies"]["skipped"], 1, "{run}");
    let roots = db::root_folders::list(&app.state.db).await.unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].id, show_root.id);
    assert_eq!(roots[0].media_kind, "show");
    assert!(db::movies::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_run_skips_a_custom_format_with_an_unknown_specification() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let mut formats: Vec<Value> = serde_json::from_str(CUSTOM_FORMATS).unwrap();
    formats.push(json!({
        "id": 99,
        "name": "Future Format",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "Release Type",
            "implementation": "ReleaseTypeSpecification",
            "implementationName": "Release Type",
            "negate": false,
            "required": false,
            "fields": [{ "order": 0, "name": "value", "value": 1, "type": "select" }]
        }]
    }));
    Fake::new()
        .with("customformat", json!(formats))
        .mount(&radarr, 1)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;

    let report = import(&app, id, "run").await;
    let names: Vec<String> = db::custom_formats::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert!(names.iter().any(|name| name == "x265 (HD)"), "{report}");
    assert!(
        !names.iter().any(|name| name == "Future Format"),
        "{report}"
    );
    assert_eq!(report["customFormats"]["skipped"], 1, "{report}");
    assert!(
        report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("Future Format")),
        "{report}"
    );
}

#[tokio::test]
async fn an_excluded_movie_is_skipped_by_import_and_preview() {
    let (app, _tmdb) = app().await;
    db::import_exclusions::exclude_movie(&app.state.db, 603, "The Matrix")
        .await
        .unwrap();
    let radarr = MockServer::start().await;
    single(&fixture_profile(0), "/movies", "hd.mkv", 1_000)
        .mount(&radarr, 2)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;

    // The preview counts it as skipped, exactly as a run treats it.
    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "movies"), 0, "{preview}");
    assert_eq!(preview["movies"]["skipped"], 1, "{preview}");

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "movies"), 0, "{run}");
    assert_eq!(run["movies"]["skipped"], 1, "{run}");
    assert!(
        run["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("import exclusion list")),
        "{run}"
    );
    assert!(db::movies::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_target_quality_profile_of_a_source_is_used() {
    let (app, _tmdb) = app().await;
    let (status, profile) = app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Target",
                "cutoff": 7,
                "items": [
                    { "type": "quality", "qualityId": 4, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let target = profile["id"].as_i64().unwrap();
    let radarr = MockServer::start().await;
    Fake::new().mount(&radarr, 1).await;
    let id = add_source(&app, "Main", &radarr, Some(target)).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "qualityProfiles"), 0, "{report}");
    assert!(created(&report, "movies") > 0, "{report}");
    let movies = db::movies::list(&app.state.db).await.unwrap();
    assert!(!movies.is_empty());
    for movie in movies {
        let used: Vec<i64> = movie
            .profiles
            .iter()
            .map(|link| i64::from(link.quality_profile_id))
            .collect();
        assert_eq!(used, vec![target], "{}", movie.model.title);
    }
}

#[tokio::test]
async fn two_sources_merge_into_one_movie_with_two_profiles_and_two_files() {
    let (app, _tmdb) = app().await;
    let (hd, uhd) = (fixture_profile(0), fixture_profile(1));
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    single(&hd, "/movies", "hd.mkv", 1_000).mount(&a, 1).await;
    single(&uhd, "/movies-4k", "uhd.mkv", 5_000)
        .mount(&b, 2)
        .await;
    let source_a = add_source(&app, "HD", &a, None).await;
    let source_b = add_source(&app, "UHD", &b, None).await;

    let first = import(&app, source_a, "run").await;
    assert_eq!(created(&first, "movies"), 1, "{first}");
    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "movies"), 0, "{report}");
    assert_eq!(report["movies"]["matched"], 1, "{report}");
    let title = matrix(&uhd, "/movies-4k", "uhd.mkv", 5_000)["title"].clone();
    assert_eq!(report["mergedMovies"], json!([title]), "{report}");
    assert!(
        report["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("outside the movie folder")
                && note.contains("/movies-4k/The Matrix (1999)/uhd.mkv")
        }),
        "the report names the file outside the movie folder: {report}"
    );

    let movies = db::movies::list(&app.state.db).await.unwrap();
    let matrix: Vec<_> = movies.iter().filter(|m| m.model.tmdb_id == 603).collect();
    assert_eq!(matrix.len(), 1);
    let movie = matrix[0];
    assert_eq!(movie.profiles.len(), 2);

    let profile_a = store::map_for(&app.state.db, source_a, store::QUALITY_PROFILE)
        .await
        .unwrap()[&i32::try_from(hd["id"].as_i64().unwrap()).unwrap()];
    let primary = movie.profiles.iter().find(|link| link.is_primary).unwrap();
    assert_eq!(primary.quality_profile_id, profile_a);

    let files = db::movies::files_of(&app.state.db, movie.model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let mut linked: Vec<i32> = movie.profiles.iter().filter_map(|l| l.file_id).collect();
    linked.sort_unstable();
    let mut ids: Vec<i32> = files.iter().map(|f| f.id).collect();
    ids.sort_unstable();
    assert_eq!(linked, ids, "each profile has its own file");
    let first_file = files.iter().find(|f| f.relative_path == "hd.mkv").unwrap();
    assert_eq!(first_file.size, 1_000);
    let second_file = files.iter().find(|f| f.size == 5_000).unwrap();
    assert_eq!(
        second_file.relative_path,
        "/movies-4k/The Matrix (1999)/uhd.mkv"
    );

    let again = import(&app, source_b, "run").await;
    for (kind, count) in all_created(&again) {
        assert_eq!(count, 0, "{kind} created again: {again}");
    }
    let files = db::movies::files_of(&app.state.db, movie.model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
}

#[tokio::test]
async fn a_radarr_import_keeps_the_movie_file_scene_name_release_group_and_edition() {
    let (app, _tmdb) = app().await;
    let profile = fixture_profile(0);
    let (first, second) = (MockServer::start().await, MockServer::start().await);
    let mut movie = matrix(&profile, "/movies", "first.mkv", 1_000);
    movie["movieFile"]["sceneName"] =
        json!("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS");
    movie["movieFile"]["releaseGroup"] = json!("SPARKS");
    movie["movieFile"]["edition"] = json!("Directors Cut");
    movie["movieFile"]["indexerFlags"] = json!(33);
    single(&profile, "/movies", "first.mkv", 1_000)
        .with("movie", json!([movie]))
        .mount(&first, 1)
        .await;
    let mut merged = matrix(&profile, "/movies", "second.mkv", 2_000);
    merged["movieFile"]["sceneName"] = json!("The.Matrix.1999.IMAX.1080p.BluRay.x264-SECOND");
    merged["movieFile"]["releaseGroup"] = json!("SECOND");
    merged["movieFile"]["edition"] = json!("IMAX");
    merged["movieFile"]["indexerFlags"] = json!(4);
    single(&profile, "/movies", "second.mkv", 2_000)
        .with("movie", json!([merged]))
        .mount(&second, 1)
        .await;
    let source_a = add_source(&app, "First", &first, None).await;
    let source_b = add_source(&app, "Second", &second, None).await;

    let report = import(&app, source_a, "run").await;
    assert_eq!(created(&report, "movies"), 1, "{report}");
    let report = import(&app, source_b, "run").await;
    assert_eq!(report["movies"]["matched"], 1, "{report}");

    let movies = db::movies::list(&app.state.db).await.unwrap();
    let files = db::movies::files_of(&app.state.db, movies[0].model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let first_file = files
        .iter()
        .find(|f| f.relative_path == "first.mkv")
        .unwrap();
    assert_eq!(
        first_file.scene_name.as_deref(),
        Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
    );
    assert_eq!(first_file.release_group.as_deref(), Some("SPARKS"));
    assert_eq!(first_file.edition.as_deref(), Some("Directors Cut"));
    assert_eq!(first_file.indexer_flags, Some(json!([1, 32])));
    let second_file = files
        .iter()
        .find(|f| f.relative_path == "second.mkv")
        .unwrap();
    assert_eq!(
        second_file.scene_name.as_deref(),
        Some("The.Matrix.1999.IMAX.1080p.BluRay.x264-SECOND")
    );
    assert_eq!(second_file.release_group.as_deref(), Some("SECOND"));
    assert_eq!(second_file.edition.as_deref(), Some("IMAX"));
    assert_eq!(second_file.indexer_flags, Some(json!([4])));
}

#[tokio::test]
async fn a_radarr_import_stores_blank_release_values_as_null_and_fills_missing_values_on_merge() {
    let (app, _tmdb) = app().await;
    let profile = fixture_profile(0);
    let (first, second) = (MockServer::start().await, MockServer::start().await);
    let mut blank = matrix(&profile, "/movies", "first.mkv", 1_000);
    blank["movieFile"]["sceneName"] = json!("   ");
    blank["movieFile"]["releaseGroup"] = json!("");
    blank["movieFile"]["edition"] = json!(" \t ");
    single(&profile, "/movies", "first.mkv", 1_000)
        .with("movie", json!([blank]))
        .mount(&first, 1)
        .await;
    let mut merged = matrix(&profile, "/movies", "first.mkv", 1_000);
    merged["movieFile"]["sceneName"] =
        json!("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS");
    merged["movieFile"]["releaseGroup"] = json!("SPARKS");
    merged["movieFile"]["edition"] = json!("Directors Cut");
    single(&profile, "/movies", "first.mkv", 1_000)
        .with("movie", json!([merged]))
        .mount(&second, 1)
        .await;
    let source_a = add_source(&app, "First", &first, None).await;
    let source_b = add_source(&app, "Second", &second, None).await;

    import(&app, source_a, "run").await;
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let movie_id = movies
        .iter()
        .find(|movie| movie.model.tmdb_id == 603)
        .unwrap()
        .model
        .id;
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].scene_name, None);
    assert_eq!(files[0].release_group, None);
    assert_eq!(files[0].edition, None);

    let report = import(&app, source_b, "run").await;
    assert_eq!(report["movies"]["matched"], 1, "{report}");
    let files = db::movies::files_of(&app.state.db, movie_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].scene_name.as_deref(),
        Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
    );
    assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));
    assert_eq!(files[0].edition.as_deref(), Some("Directors Cut"));
}

#[tokio::test]
async fn a_radarr_import_maps_zero_flags_as_known_empty_and_null_as_unknown() {
    let (app, _tmdb) = app().await;
    let profile = fixture_profile(0);
    let (zero_server, null_server) = (MockServer::start().await, MockServer::start().await);
    let mut zero = matrix(&profile, "/movies", "zero.mkv", 1_000);
    zero["movieFile"]["indexerFlags"] = json!(0);
    single(&profile, "/movies", "zero.mkv", 1_000)
        .with("movie", json!([zero]))
        .mount(&zero_server, 1)
        .await;
    let mut missing = matrix(&profile, "/movies", "missing.mkv", 2_000);
    missing["movieFile"]["indexerFlags"] = Value::Null;
    single(&profile, "/movies", "missing.mkv", 2_000)
        .with("movie", json!([missing]))
        .mount(&null_server, 1)
        .await;
    let zero_source = add_source(&app, "Zero", &zero_server, None).await;
    let null_source = add_source(&app, "Null", &null_server, None).await;

    import(&app, zero_source, "run").await;
    let report = import(&app, null_source, "run").await;
    assert_eq!(report["movies"]["matched"], 1, "{report}");
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let files = db::movies::files_of(&app.state.db, movies[0].model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let zero_file = files
        .iter()
        .find(|file| file.relative_path == "zero.mkv")
        .unwrap();
    assert_eq!(zero_file.indexer_flags, Some(json!([])));
    let null_file = files
        .iter()
        .find(|file| file.relative_path == "missing.mkv")
        .unwrap();
    assert_eq!(null_file.indexer_flags, None);
}

#[tokio::test]
async fn two_sources_with_the_same_profile_keep_the_earlier_file_on_equal_size() {
    let (app, _tmdb) = app().await;
    let mut hd = fixture_profile(0);
    hd["name"] = json!("Import Equal HD");
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    single(&hd, "/movies", "a.mkv", 1_000).mount(&a, 1).await;
    single(&hd, "/movies", "b.mkv", 1_000).mount(&b, 1).await;
    let source_a = add_source(&app, "A", &a, None).await;
    let source_b = add_source(&app, "B", &b, None).await;

    import(&app, source_a, "run").await;
    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "movies"), 0, "{report}");
    assert_eq!(report["movies"]["matched"], 1, "{report}");

    let movies = db::movies::list(&app.state.db).await.unwrap();
    let movie = movies
        .iter()
        .find(|movie| movie.model.tmdb_id == 603)
        .unwrap();
    assert_eq!(movie.profiles.len(), 1);
    let files = db::movies::files_of(&app.state.db, movie.model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let earlier = files
        .iter()
        .find(|file| file.relative_path == "a.mkv")
        .unwrap();
    assert!(files.iter().any(|file| file.relative_path == "b.mkv"));
    let link = movie
        .profiles
        .iter()
        .find(|link| link.file_id.is_some())
        .unwrap();
    assert_eq!(
        link.file_id,
        Some(earlier.id),
        "equal sizes must keep the earlier source's file as the managed one"
    );
}

#[tokio::test]
async fn two_sources_with_the_same_profile_name_but_different_scores_are_kept_apart() {
    let (app, _tmdb) = app().await;
    let first = fixture_profile(0);
    let mut second = first.clone();
    second["formatItems"][1]["score"] = json!(-500);
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    single(&first, "/movies", "a.mkv", 1_000).mount(&a, 1).await;
    single(&second, "/movies", "b.mkv", 2_000)
        .mount(&b, 1)
        .await;
    let source_a = add_source(&app, "A", &a, None).await;
    let source_b = add_source(&app, "B", &b, None).await;

    import(&app, source_a, "run").await;
    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "qualityProfiles"), 1, "{report}");

    let name = first["name"].as_str().unwrap();
    let mut names: Vec<String> = db::profiles::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .filter(|row| row.starts_with(name))
        .collect();
    names.sort();
    // A default profile already has this name, so each source's copy is
    // suffixed with the source name.
    let mut expected = vec![
        name.to_owned(),
        format!("{name} (A)"),
        format!("{name} (B)"),
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(
        db::custom_formats::list(&app.state.db).await.unwrap().len(),
        2
    );
    let notes = report["notes"].to_string();
    assert!(notes.contains(&format!("{name} (B)")), "{notes}");
}

#[tokio::test]
async fn a_member_without_import_run_cannot_use_the_source() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    Fake::new().mount(&radarr, 0).await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let (_, cookie, _) = app.member("viewer@example.com", &["library:read"]).await;

    let (status, _, body) = app
        .send(
            Method::POST,
            &format!("{SOURCES}/{id}/preview"),
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn a_prowlarr_run_imports_indexers_and_a_second_run_creates_nothing() {
    let (app, _tmdb) = app().await;
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            tv_categories: serde_json::json!([]),
            name: "Example Tracker".to_owned(),
            kind: "torznab".to_owned(),
            url: "http://elsewhere.test/api".to_owned(),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new(KEY)),
            categories: json!([2000]),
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
            tags: vec![],
        },
    )
    .await
    .unwrap();
    let server = MockServer::start().await;
    let mut prowlarr: Vec<Value> = serde_json::from_str(PROWLARR_INDEXERS).unwrap();
    prowlarr[0]["enableRss"] = json!(true);
    prowlarr[0]["enableAutomaticSearch"] = json!(true);
    prowlarr[0]["enableInteractiveSearch"] = json!(false);
    mount_prowlarr_body(&server, 2, json!(prowlarr).to_string()).await;
    let id = add_prowlarr_source(&app, "Prowlarr", &server).await;

    let report = import(&app, id, "run").await;
    assert_eq!(report["indexers"]["created"], 3, "{report}");

    let indexers = db::indexers::list(&app.state.db).await.unwrap();
    assert_eq!(indexers.len(), 4, "{report}");
    let by_name = |name: &str| {
        indexers
            .iter()
            .find(|row| row.model.name == name)
            .unwrap_or_else(|| panic!("no indexer {name}: {report}"))
    };
    let renamed = by_name("Example Tracker (Prowlarr)");
    assert_eq!(renamed.model.kind, "torznab");
    assert_eq!(renamed.model.url, format!("{}/1/api", server.uri()));
    assert_eq!(renamed.model.categories, json!([2000]));
    assert_eq!(renamed.model.tv_categories, json!([5000]));
    assert_eq!(renamed.model.priority, 25);
    assert!(renamed.model.enabled);
    assert!(renamed.model.enable_rss);
    assert!(renamed.model.enable_automatic_search);
    assert!(!renamed.model.enable_interactive_search);
    assert_eq!(renamed.model.proxy_id, None);
    assert!(renamed.tags.is_empty());
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &renamed.model.api_key)
            .unwrap()
            .expose(),
        KEY
    );
    let geek = by_name("NZBgeek");
    assert_eq!(geek.model.kind, "newznab");
    assert_eq!(geek.model.url, format!("{}/2/api", server.uri()));
    assert_eq!(geek.model.categories, json!([]));
    assert_eq!(geek.model.tv_categories, json!([5030, 5040]));
    assert_eq!(geek.model.priority, 30);
    let rss = by_name("Torrent RSS");
    assert_eq!(rss.model.kind, "torznab");
    assert_eq!(rss.model.url, format!("{}/3/api", server.uri()));
    assert_eq!(rss.model.categories, json!([2000, 2040]));
    assert_eq!(rss.model.tv_categories, json!([]));
    assert_eq!(rss.model.priority, 1);

    assert_eq!(
        store::map_for(&app.state.db, id, store::INDEXER)
            .await
            .unwrap()
            .len(),
        3
    );
    assert!(last_import_at(&app, id).await.is_some());
    assert!(
        report["notes"].to_string().contains("Prowlarr"),
        "{}",
        report["notes"]
    );

    let second = import(&app, id, "run").await;
    assert_eq!(second["indexers"]["created"], 0, "{second}");
    assert_eq!(db::indexers::list(&app.state.db).await.unwrap().len(), 4);
    assert_eq!(
        store::map_for(&app.state.db, id, store::INDEXER)
            .await
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn a_prowlarr_preview_writes_nothing() {
    let (app, _tmdb) = app().await;
    let server = MockServer::start().await;
    mount_prowlarr(&server, 1).await;
    let id = add_prowlarr_source(&app, "Prowlarr", &server).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(preview["indexers"]["created"], 3, "{preview}");
    assert!(db::indexers::list(&app.state.db).await.unwrap().is_empty());
    assert!(
        store::map_for(&app.state.db, id, store::INDEXER)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(last_import_at(&app, id).await, None);
}

/// The sources in the order the list returns them.
async fn source_names(app: &App) -> Vec<String> {
    let (status, body) = app.owner(Method::GET, SOURCES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array()
        .unwrap()
        .iter()
        .map(|source| source["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_order_of_sources_can_be_changed() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let source_a = add_source(&app, "A", &a, None).await;
    let source_b = add_source(&app, "B", &b, None).await;
    assert_eq!(source_names(&app).await, ["A", "B"]);

    let (status, body) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/order"),
            Some(json!({ "ids": [source_b, source_a] })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(source_names(&app).await, ["B", "A"]);

    let (status, body) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/order"),
            Some(json!({ "ids": [source_b] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(source_names(&app).await, ["B", "A"]);
}

#[tokio::test]
async fn source_changes_are_audited_without_the_key() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let other = MockServer::start().await;
    single(&fixture_profile(0), "/movies", "hd.mkv", 1_000)
        .mount(&radarr, 2)
        .await;
    let main = add_source(&app, "Main", &radarr, None).await;
    let second = add_source(&app, "Second", &other, None).await;
    let fresh_key = "fresh-source-key-0123456789";

    let (status, updated_reply) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{main}"),
            Some(json!({ "name": "Renamed", "apiKey": fresh_key })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated_reply}");
    assert!(
        !updated_reply.to_string().contains(fresh_key),
        "{updated_reply}"
    );

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/order"),
            Some(json!({ "ids": [second, main] })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    let (_, before_preview) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=import_source.run",
            None,
        )
        .await;
    assert_eq!(before_preview["total"], 0, "{before_preview}");
    import(&app, main, "preview").await;
    let (_, after_preview) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=import_source.run",
            None,
        )
        .await;
    assert_eq!(after_preview["total"], 0, "{after_preview}");

    let report = import(&app, main, "run").await;

    let (status, _) = app
        .owner(Method::DELETE, &format!("{SOURCES}/{second}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?targetKind=import_source&pageSize=100",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let items = audit["items"].as_array().unwrap();
    let actions: Vec<&str> = items
        .iter()
        .map(|entry| entry["action"].as_str().unwrap())
        .collect();
    for action in [
        "import_source.created",
        "import_source.updated",
        "import_source.reordered",
        "import_source.run",
        "import_source.deleted",
    ] {
        assert!(actions.contains(&action), "missing {action}: {audit}");
    }

    let created: Vec<(&str, &str)> = items
        .iter()
        .filter(|entry| entry["action"] == "import_source.created")
        .map(|entry| {
            (
                entry["data"]["name"].as_str().unwrap(),
                entry["data"]["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(created.contains(&("Main", "radarr")), "{audit}");
    assert!(created.contains(&("Second", "radarr")), "{audit}");

    let updated = items
        .iter()
        .find(|entry| entry["action"] == "import_source.updated")
        .unwrap();
    assert_eq!(updated["targetId"], json!(main.to_string()), "{updated}");
    assert_eq!(updated["data"]["name"]["old"], "Main", "{updated}");
    assert_eq!(updated["data"]["name"]["new"], "Renamed", "{updated}");
    assert_eq!(updated["data"]["apiKey"], "changed", "{updated}");

    let reordered = items
        .iter()
        .find(|entry| entry["action"] == "import_source.reordered")
        .unwrap();
    assert_eq!(
        reordered["data"]["sources"],
        json!([
            { "id": second, "name": "Second", "kind": "radarr" },
            { "id": main, "name": "Renamed", "kind": "radarr" },
        ]),
        "{reordered}"
    );

    let run = items
        .iter()
        .find(|entry| entry["action"] == "import_source.run")
        .unwrap();
    assert_eq!(run["targetId"], json!(main.to_string()), "{run}");
    assert_eq!(run["data"]["name"], "Renamed", "{run}");
    assert_eq!(run["data"]["kind"], "radarr", "{run}");

    let deleted = items
        .iter()
        .find(|entry| entry["action"] == "import_source.deleted")
        .unwrap();
    assert_eq!(deleted["targetId"], json!(second.to_string()), "{deleted}");
    assert_eq!(deleted["data"]["name"], "Second", "{deleted}");
    assert_eq!(deleted["data"]["kind"], "radarr", "{deleted}");

    for text in [report.to_string(), audit.to_string()] {
        assert!(!text.contains(KEY), "initial key leaked");
        assert!(!text.contains(fresh_key), "new key leaked");
    }
}

#[tokio::test]
async fn source_url_changes_do_not_write_credentials_to_the_audit_log() {
    let (app, _tmdb) = app().await;
    let old_url = "http://old-user:old-pass@radarr.test:7878/api?apikey=old-query-secret";
    let new_url = "http://new-user:new-pass@radarr.test:7878/api?apikey=new-query-secret";
    let (status, created) = app
        .owner(
            Method::POST,
            SOURCES,
            Some(json!({
                "kind": "radarr",
                "name": "Main",
                "url": old_url,
                "apiKey": KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "the source was not created");
    let id = i32::try_from(created["id"].as_i64().unwrap()).unwrap();
    let replacement_key = "replacement-key-0123456789";
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{id}"),
            Some(json!({ "url": new_url, "apiKey": replacement_key })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the source was not updated");

    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?targetKind=import_source&pageSize=100",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the audit log was not readable");
    let updated = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["action"] == "import_source.updated")
        .unwrap();
    assert_eq!(
        updated["data"]["url"], "changed",
        "the URL was not marked changed"
    );
    let text = audit.to_string();
    for credential in [
        "old-user",
        "old-pass",
        "old-query-secret",
        "new-user",
        "new-pass",
        "new-query-secret",
        replacement_key,
        KEY,
    ] {
        assert!(
            !text.contains(credential),
            "the audit log holds a credential"
        );
    }
}

#[tokio::test]
async fn a_prowlarr_source_is_ordered_with_the_radarr_ones_and_imports_indexers_only() {
    let (app, _tmdb) = app().await;
    let (radarr, prowlarr) = (MockServer::start().await, MockServer::start().await);
    let radarr_id = add_source(&app, "Radarr", &radarr, None).await;
    let prowlarr_id = add_prowlarr_source(&app, "Prowlarr", &prowlarr).await;

    let (status, body) = app.owner(Method::GET, SOURCES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body.as_array().unwrap();
    assert_eq!(listed[1]["kind"], "prowlarr", "{body}");
    assert_eq!(
        listed[1]["position"],
        listed[0]["position"].as_i64().unwrap() + 1
    );
    assert_eq!(listed[1]["resources"], json!(["indexers"]), "{body}");
    assert_eq!(listed[1]["importQualityDefinitions"], false, "{body}");
    assert_eq!(
        listed[0]["resources"].as_array().unwrap().len(),
        8,
        "{body}"
    );

    let (status, body) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/order"),
            Some(json!({ "ids": [prowlarr_id, radarr_id] })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(source_names(&app).await, ["Prowlarr", "Radarr"]);

    for extra in [
        json!({"resources": ["indexers", "tags"]}),
        json!({"importQualityDefinitions": true}),
    ] {
        let mut body = json!({"kind": "prowlarr", "name": "Other", "url": "http://prowlarr:9697", "apiKey": KEY});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, body) = app.owner(Method::POST, SOURCES, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[tokio::test]
async fn a_source_imports_only_the_groups_it_lists() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(json_body(ROOT_FOLDERS, 200))
        .expect(1)
        .mount(&radarr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/qualitydefinition"))
        .respond_with(json_body(DEFINITIONS, 200))
        .expect(1)
        .mount(&radarr)
        .await;
    let (status, source) = app
        .owner(
            Method::POST,
            SOURCES,
            Some(json!({
                "kind": "radarr", "name": "Roots", "url": radarr.uri(), "apiKey": KEY,
                "resources": ["rootFolders"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    assert_eq!(source["resources"], json!(["rootFolders"]));
    assert_eq!(source["importQualityDefinitions"], json!(false));
    let id = i32::try_from(source["id"].as_i64().unwrap()).unwrap();

    let report = import(&app, id, "run").await;
    assert!(created(&report, "rootFolders") > 0, "{report}");
    assert_eq!(created(&report, "movies"), 0, "{report}");
    assert_eq!(report["movies"]["skipped"], json!(0), "{report}");
    assert_eq!(db::movies::list(&app.state.db).await.unwrap().len(), 0);
    assert_eq!(created(&report, "qualityDefinitions"), 0, "{report}");
}

/// Adds a source with extra body fields.
async fn add_source_extra(app: &App, name: &str, radarr: &MockServer, extra: Value) -> i32 {
    let mut body = json!({
        "kind": "radarr", "name": name, "url": radarr.uri(), "apiKey": KEY,
    });
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            body[key] = value;
        }
    }
    let (status, source) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    i32::try_from(source["id"].as_i64().unwrap()).unwrap()
}

#[tokio::test]
async fn quality_definitions_are_applied_only_when_asked() {
    let (app, _tmdb) = app().await;
    let mut definitions: Vec<Value> = serde_json::from_str(DEFINITIONS).unwrap();
    let quality_id = i32::try_from(definitions[0]["quality"]["id"].as_i64().unwrap()).unwrap();
    let before = db::quality_definitions::find(&app.state.db, quality_id)
        .await
        .unwrap()
        .unwrap();
    definitions[0]["maxSize"] = json!(123.5);
    definitions[0]["minSize"] = json!(1.5);
    let changed = json!(definitions);
    let plain_server = MockServer::start().await;
    Fake::new()
        .with("qualitydefinition", changed.clone())
        .mount(&plain_server, 1)
        .await;
    let applied_server = MockServer::start().await;
    Fake::new()
        .with("qualitydefinition", changed)
        .mount(&applied_server, 1)
        .await;

    let plain = add_source(&app, "Plain", &plain_server, None).await;
    let report = import(&app, plain, "run").await;
    assert_eq!(created(&report, "qualityDefinitions"), 0, "{report}");
    assert_eq!(
        report["qualityDefinitions"]["skipped"],
        json!(definitions.len()),
        "{report}"
    );
    let row = db::quality_definitions::find(&app.state.db, quality_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row, before);

    let applied = add_source_extra(
        &app,
        "Defs",
        &applied_server,
        json!({ "importQualityDefinitions": true }),
    )
    .await;
    let report = import(&app, applied, "run").await;
    assert!(created(&report, "qualityDefinitions") > 0, "{report}");
    let row = db::quality_definitions::find(&app.state.db, quality_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.min_size, 1.5);
    assert_eq!(row.max_size, Some(123.5));
    assert_ne!(row, before);
}

#[tokio::test]
async fn an_invalid_imported_quality_definition_is_skipped() {
    let (app, _tmdb) = app().await;
    let mut definitions: Vec<Value> = serde_json::from_str(DEFINITIONS).unwrap();
    let quality_id = i32::try_from(definitions[0]["quality"]["id"].as_i64().unwrap()).unwrap();
    let before = db::quality_definitions::find(&app.state.db, quality_id)
        .await
        .unwrap()
        .unwrap();
    // A maximum below the minimum: the API would refuse this change.
    definitions[0]["minSize"] = json!(50.0);
    definitions[0]["maxSize"] = json!(10.0);
    definitions[0]["preferredSize"] = Value::Null;
    let server = MockServer::start().await;
    Fake::new()
        .with("qualitydefinition", json!(definitions))
        .mount(&server, 1)
        .await;
    let source = add_source_extra(
        &app,
        "BadDefs",
        &server,
        json!({ "importQualityDefinitions": true }),
    )
    .await;
    let report = import(&app, source, "run").await;
    assert_eq!(created(&report, "qualityDefinitions"), 0, "{report}");
    assert_eq!(
        report["qualityDefinitions"]["skipped"],
        json!(1),
        "{report}"
    );
    assert_eq!(
        report["qualityDefinitions"]["matched"],
        json!(definitions.len() - 1),
        "{report}"
    );
    let row = db::quality_definitions::find(&app.state.db, quality_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row, before);
}

const STATUS: &str = r#"{"appName":"Radarr","instanceName":"Docker","version":"5.2.6.8376"}"#;

#[tokio::test]
async fn a_connection_is_tested_without_being_saved() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(json_body(STATUS, 200))
        .expect(1)
        .mount(&radarr)
        .await;

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "url": radarr.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["appName"], json!("Radarr"));
    assert_eq!(body["instanceName"], json!("Docker"));
    assert_eq!(body["version"], json!("5.2.6.8376"));
    assert!(store::list(&app.state.db).await.unwrap().is_empty());

    let rejecting = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&rejecting)
        .await;
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "url": rejecting.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "url": " ", "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

#[tokio::test]
async fn a_prowlarr_connection_is_tested_without_being_saved() {
    let (app, _tmdb) = app().await;
    let prowlarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .and(wiremock::matchers::header("X-Api-Key", KEY))
        .respond_with(json_body(
            r#"{"appName":"Prowlarr","instanceName":"Docker","version":"2.3.0.5236"}"#,
            200,
        ))
        .expect(1)
        .mount(&prowlarr)
        .await;

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({
                "kind": "prowlarr",
                "url": prowlarr.uri(),
                "apiKey": KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["appName"], json!("Prowlarr"));
    assert_eq!(body["instanceName"], json!("Docker"));
    assert_eq!(body["version"], json!("2.3.0.5236"));
    assert!(store::list(&app.state.db).await.unwrap().is_empty());

    let rejecting = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&rejecting)
        .await;
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({
                "kind": "prowlarr",
                "url": rejecting.uri(),
                "apiKey": KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({
                "kind": "lidarr",
                "url": prowlarr.uri(),
                "apiKey": KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

// -- Sonarr import (issue #97) ---------------------------------------------

const SONARR_SERIES: &str = include_str!("../../../fixtures/sonarr/series.json");
const SONARR_EPISODES: &str = include_str!("../../../fixtures/sonarr/episode.json");
const SONARR_ROOT_FOLDERS: &str = include_str!("../../../fixtures/sonarr/rootfolder.json");
const SONARR_TAGS: &str = include_str!("../../../fixtures/sonarr/tag.json");
const SONARR_PROFILES: &str = include_str!("../../../fixtures/sonarr/qualityprofile.json");
const SONARR_INDEXERS: &str = include_str!("../../../fixtures/sonarr/indexer.json");
const SONARR_CLIENTS: &str = include_str!("../../../fixtures/sonarr/downloadclient.json");

/// The bodies of a fake Sonarr, one per endpoint the import reads. The
/// episode listing of the fixture series (id 7) serves the episode fixture.
struct FakeSonarr(Vec<(&'static str, String)>, String);

impl FakeSonarr {
    fn new() -> Self {
        Self(
            vec![
                ("rootfolder", SONARR_ROOT_FOLDERS.to_owned()),
                ("tag", SONARR_TAGS.to_owned()),
                ("qualityprofile", SONARR_PROFILES.to_owned()),
                ("series", SONARR_SERIES.to_owned()),
                ("indexer", SONARR_INDEXERS.to_owned()),
                ("downloadclient", SONARR_CLIENTS.to_owned()),
            ],
            SONARR_EPISODES.to_owned(),
        )
    }

    fn with(mut self, endpoint: &str, body: Value) -> Self {
        let slot = self
            .0
            .iter_mut()
            .find(|(name, _)| *name == endpoint)
            .unwrap();
        slot.1 = body.to_string();
        self
    }

    fn with_episodes(mut self, body: Value) -> Self {
        self.1 = body.to_string();
        self
    }

    /// Serves the endpoints and expects each to be read `runs` times. Any
    /// request that is not a GET fails the test: the import never writes to
    /// Sonarr.
    async fn mount(self, server: &MockServer, runs: u64) {
        let series_ids: Vec<i64> = self
            .0
            .iter()
            .find(|(endpoint, _)| *endpoint == "series")
            .and_then(|(_, body)| serde_json::from_str::<Vec<Value>>(body).ok())
            .map(|series| {
                series
                    .iter()
                    .filter_map(|series| series["id"].as_i64())
                    .collect()
            })
            .unwrap_or_default();
        for (endpoint, body) in &self.0 {
            Mock::given(method("GET"))
                .and(path(format!("/api/v3/{endpoint}")))
                .respond_with(json_body(body, 200))
                .expect(runs)
                .mount(server)
                .await;
        }
        for series_id in series_ids {
            Mock::given(method("GET"))
                .and(path("/api/v3/episode"))
                .and(query_param("seriesId", series_id.to_string()))
                .and(query_param("includeEpisodeFile", "true"))
                .respond_with(json_body(&self.1, 200))
                .expect(runs)
                .mount(server)
                .await;
        }
        for verb in ["POST", "PUT", "PATCH", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(server)
                .await;
        }
    }
}

async fn add_sonarr_source(app: &App, name: &str, sonarr: &MockServer, target: Option<i64>) -> i32 {
    let mut body = json!({
        "kind": "sonarr", "name": name, "url": sonarr.uri(), "apiKey": KEY,
    });
    if let Some(target) = target {
        body["targetQualityProfileId"] = json!(target);
    }
    let (status, source) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    i32::try_from(source["id"].as_i64().unwrap()).unwrap()
}

async fn add_sonarr_source_extra(app: &App, name: &str, sonarr: &MockServer, extra: Value) -> i32 {
    let mut body = json!({
        "kind": "sonarr", "name": name, "url": sonarr.uri(), "apiKey": KEY,
    });
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            body[key] = value;
        }
    }
    let (status, source) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    i32::try_from(source["id"].as_i64().unwrap()).unwrap()
}

async fn add_prior_show(app: &App, root_folder_id: i32) {
    db::entities::shows::ActiveModel {
        tvdb_id: Set(Some(1)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Prior Show".into()),
        sort_title: Set("prior show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(root_folder_id),
        folder_name: Set("Prior Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn add_prior_movie(app: &App, root_folder_id: i32) {
    db::entities::movies::ActiveModel {
        tmdb_id: Set(1),
        title: Set("Prior Movie".into()),
        sort_title: Set("prior movie".into()),
        year: Set(2020),
        status: Set("released".into()),
        root_folder_id: Set(root_folder_id),
        folder_name: Set("Prior Movie (2020)".into()),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_sonarr_run_imports_an_instance_and_a_second_run_creates_nothing() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    // The imported show is an anime series in this run, so its stored
    // series type proves the source value is carried over.
    let mut series_body: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series_body[0]["seriesType"] = json!("anime");
    series_body[0]["originalLanguage"] = json!({ "id": 8, "name": "Japanese" });
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["indexerFlags"] = json!(1 | 2 | 4 | 8 | 16 | 32 | 64 | 128 | 256);
    let mut indexers: Vec<Value> = serde_json::from_str(SONARR_INDEXERS).unwrap();
    indexers[0]["enableRss"] = json!(true);
    indexers[0]["enableAutomaticSearch"] = json!(false);
    indexers[0]["enableInteractiveSearch"] = json!(true);
    FakeSonarr::new()
        .with("indexer", json!(indexers))
        .with("series", series_body)
        .with_episodes(json!(episodes))
        .mount(&sonarr, 2)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let first = import(&app, id, "run").await;
    assert_eq!(created(&first, "series"), 1, "{first}");
    assert!(created(&first, "rootFolders") > 0, "{first}");
    let roots = db::root_folders::list(&app.state.db).await.unwrap();
    assert!(!roots.is_empty(), "{first}");
    assert!(
        roots.iter().all(|root| root.media_kind == "show"),
        "a Sonarr import creates show root folders: {roots:?}"
    );
    assert!(created(&first, "qualityProfiles") > 0, "{first}");
    assert_eq!(created(&first, "indexers"), 1, "{first}");
    assert_eq!(first["indexers"]["skipped"], 1, "{first}");
    assert_eq!(created(&first, "downloadClients"), 1, "{first}");
    assert_eq!(first["downloadClients"]["skipped"], 1, "{first}");

    let indexers = db::indexers::list(&app.state.db).await.unwrap();
    let imported = indexers
        .iter()
        .find(|row| row.model.name == "Prowlarr Torznab")
        .expect("the imported Sonarr indexer");
    assert_eq!(imported.model.categories, json!([2000, 2040]));
    assert_eq!(imported.model.tv_categories, json!([5000, 5040]));
    assert!(imported.model.enable_rss);
    assert!(!imported.model.enable_automatic_search);
    assert!(imported.model.enable_interactive_search);
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1, "{first}");
    assert_eq!(shows[0].tvdb_id, Some(280619));
    assert_eq!(shows[0].tmdb_id, Some(63639));
    assert_eq!(shows[0].folder_name, "The Expanse");
    assert_eq!(shows[0].series_type, "anime");
    assert_eq!(shows[0].original_language.as_deref(), Some("ja"));
    let episodes = db::shows::episodes_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 1);
    assert!(episodes[0].monitored);
    assert_eq!(episodes[0].absolute_number, Some(1));
    assert_eq!(
        episodes[0].air_date_utc.as_deref(),
        Some("2015-12-15T03:00:00Z")
    );
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "{first}");
    assert_eq!(
        files[0].relative_path,
        "Season 1/The Expanse - S01E01 - Dulcinea Bluray-1080p.mkv"
    );
    // Sonarr quality 20 (Bluray-1080p Remux) is Unseenarr quality 30.
    assert_eq!(files[0].quality_id, 30);
    assert_eq!(files[0].languages, Some(json!(["en"])));
    assert_eq!(
        files[0].indexer_flags,
        Some(json!([1, 2, 4, 32, 128, 256, 512, 2048]))
    );
    let links = db::shows::episodes_of_file(&app.state.db, files[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 1);
    assert!(last_import_at(&app, id).await.is_some());

    let second = import(&app, id, "run").await;
    for (kind, count) in all_created(&second) {
        assert_eq!(count, 0, "{kind} created again: {second}");
    }
    assert_eq!(db::shows::list(&app.state.db).await.unwrap().len(), 1);
    assert_eq!(
        db::shows::files_of(&app.state.db, shows[0].id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_sonarr_import_stores_tvdb_numbering_and_notes_a_missing_tvdb_key() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 1, "{preview}");
    assert!(
        preview["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("No usable TVDB API key is configured")),
        "{preview}"
    );
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "series"), 1, "{run}");
    assert!(
        run["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("UNSEENARR_SETTING_TVDB_API_KEY")
                && note.contains("reports a failure")
                && note.contains("does not renumber them from TMDB")
        }),
        "{run}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].tvdb_id, Some(280619));
    assert_eq!(shows[0].tmdb_id, Some(63639));
    assert_eq!(shows[0].metadata_provider, "tvdb");
}

#[tokio::test]
async fn a_sonarr_import_with_a_tvdb_key_notes_no_missing_key() {
    let (app, _tmdb) = app().await;
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tvdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert!(
        !report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("TVDB API key")),
        "{report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows[0].metadata_provider, "tvdb");
}

#[tokio::test]
async fn a_sonarr_import_with_a_tvdb_key_from_the_environment_notes_no_missing_key() {
    let (mut app, _tmdb) = app().await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_TVDB_API_KEY".to_owned(),
        KEY.to_owned(),
    )]);
    app.router = router(app.state.clone());
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert!(
        !report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("TVDB API key")),
        "{report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows[0].metadata_provider, "tvdb");
}

#[tokio::test]
async fn a_sonarr_import_notes_a_missing_key_when_the_stored_tvdb_key_needs_reentering() {
    let (app, _tmdb) = app().await;
    db::settings::set_secret(
        &app.state.db,
        &db::secret::SecretKey::derive("a lost secret"),
        "tvdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert!(
        report["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("No usable TVDB API key is configured")),
        "{report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows[0].metadata_provider, "tvdb");
}

#[tokio::test]
async fn a_sonarr_import_without_a_tvdb_id_stores_tmdb_numbering_and_no_missing_key_note() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut series: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series[0]["tvdbId"] = json!(0);
    FakeSonarr::new()
        .with("series", series)
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert!(
        !report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("TVDB API key")),
        "{report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].metadata_provider, "tmdb");
    assert_eq!(shows[0].tmdb_id, Some(63639));
    assert_eq!(shows[0].tvdb_id, None);
}

#[tokio::test]
async fn a_sonarr_rerun_that_creates_no_show_notes_no_missing_tvdb_key() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let first = import(&app, id, "run").await;
    assert_eq!(created(&first, "series"), 1, "{first}");
    assert!(
        first["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("No usable TVDB API key is configured")),
        "{first}"
    );

    let second = import(&app, id, "run").await;
    assert_eq!(created(&second, "series"), 0, "{second}");
    assert!(
        !second["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("TVDB API key")),
        "{second}"
    );
}

#[tokio::test]
async fn a_mixed_refresh_without_a_tvdb_key_keeps_sonarr_numbering_and_refreshes_the_tmdb_show() {
    let (app, tmdb) = app().await;
    Mock::given(method("GET"))
        .and(path("/3/tv/63639"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&tmdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/63639/season/1"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&tmdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001"))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json_body(
            &json!({
                "id": 1001,
                "name": "Prior TMDB Show Refreshed",
                "original_name": "Prior TMDB Show",
                "overview": "",
                "first_air_date": "2020-01-01",
                "poster_path": null,
                "status": "Returning Series",
                "episode_run_time": [45],
                "networks": [],
                "genres": [],
                "external_ids": { "imdb_id": "tt1001001", "tvdb_id": 2001 },
                "seasons": []
            })
            .to_string(),
            200,
        ))
        .expect(1)
        .mount(&tmdb)
        .await;
    let sonarr = MockServer::start().await;
    let mut series: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series[0]["status"] = json!("continuing");
    FakeSonarr::new()
        .with("series", series)
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;
    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");

    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    let show_id = shows[0].id;
    let root_folder_id = shows[0].root_folder_id;
    assert_eq!(shows[0].metadata_provider, "tvdb");
    let before = db::shows::episodes_of(&app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(before.len(), 1);
    let before_show = db::shows::find(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before_show.refreshed_at, None);
    let tmdb_show = db::entities::shows::ActiveModel {
        tmdb_id: Set(Some(1001)),
        tvdb_id: Set(Some(2001)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Prior TMDB Show".into()),
        sort_title: Set("prior tmdb show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(root_folder_id),
        folder_name: Set("Prior TMDB Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let scheduler = Scheduler::new(app.state.clone()).await.unwrap();
    scheduler.trigger("metadata.refresh").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let row = loop {
        let row = db::tasks::find(&app.state.db, "metadata.refresh")
            .await
            .unwrap()
            .unwrap();
        if row.last_status.as_deref() == Some("failed") {
            break row;
        }
        assert_ne!(
            row.last_status.as_deref(),
            Some("ok"),
            "the refresh should need the TVDB key"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for metadata.refresh"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        row.last_error.as_deref().is_some_and(|error| {
            error.contains("1 item(s) failed to refresh")
                && error.contains("TVDB is not configured")
        }),
        "{row:?}"
    );

    let after = db::shows::episodes_of(&app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before[0].id);
    assert_eq!(after[0].season_number, before[0].season_number);
    assert_eq!(after[0].episode_number, before[0].episode_number);
    assert_eq!(after[0].title, before[0].title);
    assert_eq!(after[0].tvdb_id, before[0].tvdb_id);
    assert_eq!(after[0].absolute_number, before[0].absolute_number);
    assert_eq!(after[0].air_date, before[0].air_date);
    assert_eq!(after[0].air_date_utc, before[0].air_date_utc);
    let after_show = db::shows::find(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_show.metadata_provider, "tvdb");
    assert_eq!(after_show.refreshed_at, before_show.refreshed_at);
    let tmdb_after = db::shows::find(&app.state.db, tmdb_show.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tmdb_after.title, "Prior TMDB Show Refreshed");
    assert!(tmdb_after.refreshed_at.is_some());
}

#[tokio::test]
async fn a_sonarr_import_assigns_the_episode_file_to_its_show_profile() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let link = db::shows::primary_profile(&app.state.db, shows[0].id)
        .await
        .unwrap()
        .expect("primary show profile");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].show_profile_id, Some(link.id));
    let profile = db::profiles::find(&app.state.db, link.quality_profile_id)
        .await
        .unwrap()
        .expect("imported show quality profile");
    let mut update: db::entities::quality_profiles::ActiveModel = profile.into();
    update.cutoff_format_score = Set(0);
    update.update(&app.state.db).await.unwrap();
    let summary = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(
        summary.searched, 0,
        "a file meeting the cutoff is not a wanted episode"
    );
}

#[tokio::test]
async fn a_sonarr_imported_file_below_cutoff_is_wanted_only_when_upgrades_are_allowed() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["quality"]["quality"]["id"] = json!(3);
    episodes[0]["episodeFile"]["quality"]["quality"]["name"] = json!("WEBDL-1080p");
    episodes[0]["episodeFile"]["relativePath"] =
        json!("Season 1/The Expanse - S01E01 - Dulcinea WEBDL-1080p.mkv");
    episodes[0]["episodeFile"]["path"] =
        json!("/tv/The Expanse/Season 1/The Expanse - S01E01 - Dulcinea WEBDL-1080p.mkv");
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;
    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let link = db::shows::primary_profile(&app.state.db, shows[0].id)
        .await
        .unwrap()
        .expect("primary show profile");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files[0].show_profile_id, Some(link.id));
    assert_eq!(files[0].quality_id, 3);

    let wanted = api::missing_search::run(&app.state).await.unwrap();
    assert!(
        wanted.searched > 0,
        "a file below the cutoff with upgrades allowed is wanted"
    );
    let profile = db::profiles::find(&app.state.db, link.quality_profile_id)
        .await
        .unwrap()
        .expect("imported show quality profile");
    let mut update: db::entities::quality_profiles::ActiveModel = profile.into();
    update.upgrade_allowed = Set(false);
    update.update(&app.state.db).await.unwrap();
    let refused = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(
        refused.searched, 0,
        "a file below the cutoff without upgrades allowed is not wanted"
    );
}

#[tokio::test]
async fn a_sonarr_run_repairs_a_movie_kind_root_folder_holding_shows() {
    let (app, _tmdb) = app().await;
    let existing = db::root_folders::create(&app.state.db, "/tv".into())
        .await
        .unwrap();
    assert_eq!(existing.media_kind, "movie");
    add_prior_show(&app, existing.id).await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert_eq!(created(&report, "rootFolders"), 0, "{report}");
    assert_eq!(report["rootFolders"]["matched"], 1, "{report}");
    let repaired = db::root_folders::find(&app.state.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired.media_kind, "show");
    assert!(
        report["notes"]
            .to_string()
            .contains("was a movie root folder"),
        "{report}"
    );
}

#[tokio::test]
async fn a_sonarr_run_skips_a_movie_kind_root_folder_holding_a_movie() {
    let (app, _tmdb) = app().await;
    let existing = db::root_folders::create(&app.state.db, "/tv".into())
        .await
        .unwrap();
    add_prior_movie(&app, existing.id).await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 0, "{report}");
    assert_eq!(report["series"]["skipped"], 1, "{report}");
    assert_eq!(created(&report, "rootFolders"), 0, "{report}");
    assert_eq!(report["rootFolders"]["matched"], 0, "{report}");
    assert_eq!(report["rootFolders"]["skipped"], 1, "{report}");
    let stored = db::root_folders::find(&app.state.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.media_kind, "movie");
    assert!(
        report["notes"]
            .to_string()
            .contains("Root folder /tv skipped: it is a movie root folder."),
        "{report}"
    );
}

#[tokio::test]
async fn a_sonarr_run_skips_an_empty_movie_kind_root_folder() {
    let (app, _tmdb) = app().await;
    let existing = db::root_folders::create(&app.state.db, "/tv".into())
        .await
        .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 0, "{report}");
    assert_eq!(report["rootFolders"]["skipped"], 1, "{report}");
    let stored = db::root_folders::find(&app.state.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.media_kind, "movie");
}

#[tokio::test]
async fn a_sonarr_preview_counts_the_series_of_a_repairable_root_folder() {
    let (app, _tmdb) = app().await;
    let existing = db::root_folders::create(&app.state.db, "/tv".into())
        .await
        .unwrap();
    add_prior_show(&app, existing.id).await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "preview").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    assert_eq!(report["rootFolders"]["matched"], 1, "{report}");
    assert!(
        report["notes"]
            .to_string()
            .contains("is a movie root folder and would be changed to show"),
        "{report}"
    );
    assert!(
        !report["notes"].to_string().contains("now holds shows"),
        "{report}"
    );
    let stored = db::root_folders::find(&app.state.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.media_kind, "movie");
}

#[tokio::test]
async fn a_sonarr_import_maps_zero_flags_as_known_empty_and_null_as_unknown() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["indexerFlags"] = json!(0);
    let mut second = episodes[0].clone();
    second["id"] = json!(102);
    second["episodeNumber"] = json!(2);
    second["tvdbId"] = json!(5000002);
    second["episodeFileId"] = json!(202);
    second["episodeFile"]["id"] = json!(202);
    second["episodeFile"]["relativePath"] =
        json!("Season 1/The Expanse - S01E02 - Second Bluray-1080p.mkv");
    second["episodeFile"]["path"] =
        json!("/tv/The Expanse/Season 1/The Expanse - S01E02 - Second Bluray-1080p.mkv");
    second["episodeFile"]["indexerFlags"] = Value::Null;
    episodes.push(second);
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let zero = files
        .iter()
        .find(|file| file.relative_path.contains("S01E01"))
        .unwrap();
    assert_eq!(zero.indexer_flags, Some(json!([])));
    let null = files
        .iter()
        .find(|file| file.relative_path.contains("S01E02"))
        .unwrap();
    assert_eq!(null.indexer_flags, None);
}

#[tokio::test]
async fn a_sonarr_reimport_backfills_null_episode_flags() {
    let (app, _tmdb) = app().await;
    let (first, second) = (MockServer::start().await, MockServer::start().await);
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["indexerFlags"] = Value::Null;
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&first, 1)
        .await;
    episodes[0]["episodeFile"]["indexerFlags"] = json!(4);
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&second, 1)
        .await;
    let first_source = add_sonarr_source(&app, "First", &first, None).await;
    let second_source = add_sonarr_source(&app, "Second", &second, None).await;

    import(&app, first_source, "run").await;
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].indexer_flags, None);

    let report = import(&app, second_source, "run").await;
    assert_eq!(report["series"]["matched"], 1, "{report}");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].indexer_flags, Some(json!([4])));
}

#[tokio::test]
async fn a_sonarr_reimport_repairs_an_unmanaged_file_of_a_mapped_show() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    import(&app, id, "run").await;
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let link = db::shows::primary_profile(&app.state.db, shows[0].id)
        .await
        .unwrap()
        .expect("primary show profile");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files[0].show_profile_id, Some(link.id));
    let mut row: db::entities::episode_files::ActiveModel = files[0].clone().into();
    row.show_profile_id = Set(None);
    row.update(&app.state.db).await.unwrap();

    let again = import(&app, id, "run").await;
    assert_eq!(again["series"]["matched"], 1, "{again}");
    let repaired = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(repaired[0].show_profile_id, Some(link.id));
}

#[tokio::test]
async fn a_sonarr_preview_writes_nothing() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 1, "{preview}");
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());
    for resource in [store::SHOW, store::EPISODE_FILE] {
        let mapped = store::map_for(&app.state.db, id, resource).await.unwrap();
        assert!(mapped.is_empty(), "{resource} was mapped");
    }
    assert_eq!(last_import_at(&app, id).await, None);

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "series"), created(&preview, "series"));
    assert_eq!(db::shows::list(&app.state.db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_target_show_profile_of_a_sonarr_source_is_used() {
    let (app, _tmdb) = app().await;
    let (status, profile) = app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Target Show Profile",
                "mediaKind": "show",
                "cutoff": 7,
                "items": [
                    { "type": "quality", "qualityId": 4, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let target = profile["id"].as_i64().unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 1).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, Some(target)).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "qualityProfiles"), 0, "{report}");
    assert_eq!(created(&report, "series"), 1, "{report}");
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    let links = db::shows::profiles_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(i64::from(links[0].quality_profile_id), target);
}

#[tokio::test]
async fn a_movie_target_profile_is_refused_for_a_sonarr_source() {
    let (app, _tmdb) = app().await;
    let (status, profiles) = app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{profiles}");
    let movie_profile = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["mediaKind"] == "movie")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let body = json!({
        "kind": "sonarr", "name": "Main", "url": "http://sonarr:8989",
        "apiKey": KEY, "targetQualityProfileId": movie_profile,
    });
    let (status, reply) = app.owner(Method::POST, SOURCES, Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

/// A minimal Sonarr quality profile with one allowed quality.
fn sonarr_profile() -> Value {
    json!([{
        "id": 1,
        "name": "UHD",
        "upgradeAllowed": true,
        "cutoff": 19,
        "items": [{
            "id": 19,
            "name": "Bluray-2160p",
            "quality": { "id": 19, "name": "Bluray-2160p", "source": "bluray", "resolution": 2160 },
            "items": [],
            "allowed": true,
        }],
        "minFormatScore": 0,
        "cutoffFormatScore": 0,
        "minUpgradeFormatScore": 1,
        "formatItems": [],
    }])
}

#[tokio::test]
async fn two_sonarr_sources_merge_into_one_show_with_two_profiles_and_files() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    let mut episodes_b: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes_b[0]["episodeFile"]["relativePath"] = json!("Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["path"] = json!("/tv/The Expanse/Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["size"] = json!(9_000_000_000i64);
    FakeSonarr::new()
        .with("qualityprofile", sonarr_profile())
        .with_episodes(json!(episodes_b))
        .mount(&b, 2)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source(&app, "B", &b, None).await;

    let first = import(&app, source_a, "run").await;
    assert_eq!(created(&first, "series"), 1, "{first}");
    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "series"), 0, "{report}");
    assert_eq!(report["series"]["matched"], 1, "{report}");
    assert_eq!(report["mergedShows"], json!(["The Expanse"]), "{report}");

    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    let links = db::shows::profiles_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 2, "two profiles for two sources");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let first_file = files
        .iter()
        .find(|file| file.relative_path.contains("Dulcinea"))
        .expect("the first source's file");
    let second_file = files
        .iter()
        .find(|file| file.relative_path == "Season 1/uhd.mkv")
        .expect("the second source's file");
    assert_eq!(first_file.show_profile_id, Some(links[0].id));
    assert_eq!(second_file.show_profile_id, Some(links[1].id));

    let again = import(&app, source_b, "run").await;
    for (kind, count) in all_created(&again) {
        assert_eq!(count, 0, "{kind} created again: {again}");
    }
    assert_eq!(
        db::shows::files_of(&app.state.db, shows[0].id)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn two_sonarr_sources_with_different_root_folders_record_the_second_file_real_path() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    let mut series_b: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series_b[0]["path"] = json!("/tv-4k/The Expanse");
    series_b[0]["rootFolderPath"] = json!("/tv-4k");
    let mut episodes_b: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes_b[0]["episodeFile"]["relativePath"] = json!("Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["path"] = json!("/tv-4k/The Expanse/Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["size"] = json!(9_000_000_000i64);
    FakeSonarr::new()
        .with(
            "rootfolder",
            json!([{
                "id": 2,
                "path": "/tv-4k",
                "accessible": true,
                "freeSpace": 1000000,
                "totalSpace": 2000000,
                "unmappedFolders": []
            }]),
        )
        .with("qualityprofile", sonarr_profile())
        .with("series", json!(series_b))
        .with_episodes(json!(episodes_b))
        .mount(&b, 2)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source(&app, "B", &b, None).await;

    let first = import(&app, source_a, "run").await;
    assert_eq!(created(&first, "series"), 1, "{first}");
    let preview = import(&app, source_b, "preview").await;
    assert_eq!(preview["series"]["matched"], 1, "{preview}");
    assert!(
        preview["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("outside the show folder")
                && note.contains("/tv-4k/The Expanse/Season 1/uhd.mkv")
        }),
        "the preview names the file outside the show folder: {preview}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "preview writes no file: {files:?}");

    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "series"), 0, "{report}");
    assert_eq!(report["series"]["matched"], 1, "{report}");
    assert_eq!(report["mergedShows"], json!(["The Expanse"]), "{report}");
    assert!(
        report["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("outside the show folder")
                && note.contains("/tv-4k/The Expanse/Season 1/uhd.mkv")
        }),
        "the report names the file outside the show folder: {report}"
    );

    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    let links = db::shows::profiles_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 2, "two profiles for two sources");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let second_file = files
        .iter()
        .find(|file| file.show_profile_id == Some(links[1].id))
        .expect("the second source's file");
    assert_eq!(
        second_file.relative_path,
        "/tv-4k/The Expanse/Season 1/uhd.mkv"
    );
    assert!(
        !files
            .iter()
            .any(|file| file.relative_path == "Season 1/uhd.mkv"),
        "the second file is not recorded under the first show folder: {files:?}"
    );
}

#[tokio::test]
async fn a_sonarr_import_skips_outside_files_with_relative_or_climbing_paths() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["relativePath"] = json!("Season 1/relative.mkv");
    episodes[0]["episodeFile"]["path"] = json!("Season 1/relative.mkv");
    let mut second = episodes[0].clone();
    second["id"] = json!(102);
    second["episodeNumber"] = json!(2);
    second["tvdbId"] = json!(5000002);
    second["episodeFileId"] = json!(202);
    second["episodeFile"]["id"] = json!(202);
    second["episodeFile"]["relativePath"] = json!("Season 1/climbing.mkv");
    second["episodeFile"]["path"] = json!("/tv/The Expanse/../etc/climbing.mkv");
    episodes.push(second);
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    for expected in [
        "episode file 201 (S01E01)",
        "episode file 202 (S01E02)",
        "Season 1/relative.mkv",
        "/tv/The Expanse/../etc/climbing.mkv",
    ] {
        assert!(
            report["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains(expected)),
            "the report names {expected}: {report}"
        );
    }
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    assert!(
        db::shows::files_of(&app.state.db, shows[0].id)
            .await
            .unwrap()
            .is_empty(),
        "invalid outside paths are not adopted"
    );
}

#[tokio::test]
async fn a_radarr_merge_leaves_out_an_outside_file_that_is_not_absolute() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let (hd, uhd) = (fixture_profile(0), fixture_profile(1));
    single(&hd, "/movies", "hd.mkv", 1_000).mount(&a, 1).await;
    let mut outside = matrix(&uhd, "/movies-4k", "uhd.mkv", 5_000);
    outside["movieFile"]["path"] = json!("The Matrix (1999)/uhd.mkv");
    single(&uhd, "/movies-4k", "uhd.mkv", 5_000)
        .with("movie", json!([outside]))
        .mount(&b, 2)
        .await;
    let source_a = add_source(&app, "HD", &a, None).await;
    let source_b = add_source(&app, "UHD", &b, None).await;
    import(&app, source_a, "run").await;

    let preview = import(&app, source_b, "preview").await;
    let report = import(&app, source_b, "run").await;
    for report in [&preview, &report] {
        assert_eq!(report["movies"]["matched"], 1, "{report}");
        assert!(
            report["notes"].as_array().unwrap().iter().any(|note| {
                let note = note.as_str().unwrap();
                note.contains("outside the movie folder")
                    && note.contains("The Matrix (1999)/uhd.mkv")
                    && note.contains("not adopted")
            }),
            "the report names the invalid outside file: {report}"
        );
    }
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let matrix: Vec<_> = movies.iter().filter(|m| m.model.tmdb_id == 603).collect();
    assert_eq!(matrix.len(), 1);
    assert_eq!(matrix[0].profiles.len(), 2, "the second profile is kept");
    let files = db::movies::files_of(&app.state.db, matrix[0].model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "the invalid file is not adopted: {files:?}");
    assert_eq!(files[0].relative_path, "hd.mkv");
}

#[tokio::test]
async fn a_radarr_merge_leaves_out_a_file_without_a_full_path() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let (hd, uhd) = (fixture_profile(0), fixture_profile(1));
    single(&hd, "/movies", "hd.mkv", 1_000).mount(&a, 1).await;
    let mut missing = matrix(&uhd, "/movies-4k", "uhd.mkv", 5_000);
    missing["movieFile"]["path"] = json!("");
    single(&uhd, "/movies-4k", "uhd.mkv", 5_000)
        .with("movie", json!([missing]))
        .mount(&b, 2)
        .await;
    let source_a = add_source(&app, "HD", &a, None).await;
    let source_b = add_source(&app, "UHD", &b, None).await;
    import(&app, source_a, "run").await;

    let preview = import(&app, source_b, "preview").await;
    let report = import(&app, source_b, "run").await;
    for report in [&preview, &report] {
        assert_eq!(report["movies"]["matched"], 1, "{report}");
        assert!(
            report["notes"].as_array().unwrap().iter().any(|note| {
                let note = note.as_str().unwrap();
                note.contains("The Matrix") && note.contains("no full path")
            }),
            "the report names the unplaced file: {report}"
        );
    }
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let matrix: Vec<_> = movies.iter().filter(|m| m.model.tmdb_id == 603).collect();
    assert_eq!(matrix.len(), 1);
    let files = db::movies::files_of(&app.state.db, matrix[0].model.id)
        .await
        .unwrap();
    assert_eq!(
        files.len(),
        1,
        "the unplaced file is not adopted: {files:?}"
    );
    assert_eq!(files[0].relative_path, "hd.mkv");
}

#[tokio::test]
async fn a_radarr_merge_skips_an_outside_file_when_the_second_root_folder_was_refused() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let (hd, uhd) = (fixture_profile(0), fixture_profile(1));
    single(&hd, "/movies", "hd.mkv", 1_000).mount(&a, 1).await;
    single(&uhd, "/movies-4k", "uhd.mkv", 5_000)
        .mount(&b, 2)
        .await;
    let source_a = add_source(&app, "HD", &a, None).await;
    let source_b = add_source(&app, "UHD", &b, None).await;
    import(&app, source_a, "run").await;
    let (_, cookie, _) = app.member("importer@example.com", &["import:run"]).await;

    for action in ["preview", "run"] {
        let (status, _, report) = app
            .send(
                Method::POST,
                &format!("{SOURCES}/{source_b}/{action}"),
                Some(&cookie),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["rootFolders"]["skipped"], 1, "{report}");
        assert_eq!(report["movies"]["matched"], 1, "{report}");
        assert!(
            report["notes"].as_array().unwrap().iter().any(|note| {
                let note = note.as_str().unwrap();
                note.contains("/movies-4k/The Matrix (1999)/uhd.mkv")
                    && note.contains("not adopted")
                    && note.contains("root folder")
            }),
            "the report names the file whose source root folder was refused: {report}"
        );
    }

    let movies = db::movies::list(&app.state.db).await.unwrap();
    let matrix: Vec<_> = movies.iter().filter(|m| m.model.tmdb_id == 603).collect();
    assert_eq!(matrix.len(), 1);
    assert_eq!(matrix[0].profiles.len(), 2, "the second profile is kept");
    let files = db::movies::files_of(&app.state.db, matrix[0].model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "the outside file is not adopted: {files:?}");
    assert_eq!(files[0].relative_path, "hd.mkv");
}

#[tokio::test]
async fn a_radarr_preview_reports_a_merged_movie_file_outside_its_folder() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let (hd, uhd) = (fixture_profile(0), fixture_profile(1));
    single(&hd, "/movies", "hd.mkv", 1_000).mount(&a, 1).await;
    single(&uhd, "/movies-4k", "uhd.mkv", 5_000)
        .mount(&b, 1)
        .await;
    let source_a = add_source(&app, "HD", &a, None).await;
    let source_b = add_source(&app, "UHD", &b, None).await;
    import(&app, source_a, "run").await;

    let preview = import(&app, source_b, "preview").await;
    assert_eq!(preview["movies"]["matched"], 1, "{preview}");
    assert!(
        preview["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("outside the movie folder")
                && note.contains("/movies-4k/The Matrix (1999)/uhd.mkv")
        }),
        "the preview names the file outside the movie folder: {preview}"
    );
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let matrix: Vec<_> = movies.iter().filter(|m| m.model.tmdb_id == 603).collect();
    assert_eq!(matrix.len(), 1);
    let files = db::movies::files_of(&app.state.db, matrix[0].model.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "preview writes no movie file: {files:?}");
}

#[tokio::test]
async fn a_second_sonarr_source_file_is_mapped_before_it_is_made_relative() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    let mut series_b: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series_b[0]["path"] = json!("/remote-tv/The Expanse");
    series_b[0]["rootFolderPath"] = json!("/remote-tv");
    let mut episodes_b: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes_b[0]["episodeFile"]["relativePath"] = json!("Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["path"] = json!("/remote-tv/The Expanse/Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["size"] = json!(9_000_000_000i64);
    FakeSonarr::new()
        .with(
            "rootfolder",
            json!([{
                "id": 2,
                "path": "/remote-tv",
                "accessible": true,
                "freeSpace": 1000000,
                "totalSpace": 2000000,
                "unmappedFolders": []
            }]),
        )
        .with("qualityprofile", sonarr_profile())
        .with("series", json!(series_b))
        .with_episodes(json!(episodes_b))
        .mount(&b, 1)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source_extra(
        &app,
        "B",
        &b,
        json!({ "remotePath": "/remote-tv", "localPath": "/tv-4k" }),
    )
    .await;

    import(&app, source_a, "run").await;
    let report = import(&app, source_b, "run").await;
    assert_eq!(report["series"]["matched"], 1, "{report}");
    assert!(
        report["notes"].as_array().unwrap().iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("outside the show folder")
                && note.contains("/tv-4k/The Expanse/Season 1/uhd.mkv")
                && !note.contains("/remote-tv/")
        }),
        "the report names the mapped file path: {report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert!(
        files
            .iter()
            .any(|file| file.relative_path == "/tv-4k/The Expanse/Season 1/uhd.mkv"),
        "the mapped full path is stored: {files:?}"
    );
}

#[tokio::test]
async fn a_sonarr_file_without_a_full_path_is_left_out_and_reported() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["path"] = json!("");
    let mut second = episodes[0].clone();
    second["id"] = json!(102);
    second["episodeNumber"] = json!(2);
    second["tvdbId"] = json!(5000002);
    episodes.push(second);
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&sonarr, 2)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 1, "{preview}");
    for expected in [
        "The Expanse",
        "episode file 201 (S01E01)",
        "episode file 201 (S01E02)",
        "no full path",
    ] {
        assert!(
            preview["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains(expected)),
            "the preview names {expected}: {preview}"
        );
    }
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());

    let report = import(&app, id, "run").await;
    assert_eq!(created(&report, "series"), 1, "{report}");
    for expected in [
        "The Expanse",
        "episode file 201 (S01E01)",
        "episode file 201 (S01E02)",
        "no full path",
    ] {
        assert!(
            report["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains(expected)),
            "the report names {expected}: {report}"
        );
    }
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert!(
        db::shows::files_of(&app.state.db, shows[0].id)
            .await
            .unwrap()
            .is_empty(),
        "the file is not recorded under a guessed path"
    );
}

#[tokio::test]
async fn sonarr_sources_with_the_same_show_profile_keep_the_larger_file() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    let mut episodes_b: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes_b[0]["episodeFile"]["relativePath"] = json!("Season 1/larger.mkv");
    episodes_b[0]["episodeFile"]["path"] = json!("/tv/The Expanse/Season 1/larger.mkv");
    episodes_b[0]["episodeFile"]["size"] = json!(9_000_000_000i64);
    FakeSonarr::new()
        .with_episodes(json!(episodes_b))
        .mount(&b, 1)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source(&app, "B", &b, None).await;

    import(&app, source_a, "run").await;
    let report = import(&app, source_b, "run").await;
    assert_eq!(report["series"]["matched"], 1, "{report}");
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let links = db::shows::profiles_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "one profile for the shared quality profile");
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    let earlier = files
        .iter()
        .find(|file| file.relative_path.contains("Dulcinea"))
        .expect("the earlier source's file");
    let larger = files
        .iter()
        .find(|file| file.relative_path == "Season 1/larger.mkv")
        .expect("the larger file");
    assert_eq!(larger.show_profile_id, Some(links[0].id));
    assert_eq!(earlier.show_profile_id, None);
}

#[tokio::test]
async fn two_sonarr_sources_with_one_relative_path_report_the_second_profile_limit() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    FakeSonarr::new()
        .with("qualityprofile", sonarr_profile())
        .mount(&b, 1)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source(&app, "B", &b, None).await;

    import(&app, source_a, "run").await;
    let report = import(&app, source_b, "run").await;
    assert_eq!(report["series"]["matched"], 1, "{report}");
    assert!(
        report["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("already belongs to another show profile")),
        "the report names the shared path limit: {report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let links = db::shows::profiles_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(links.len(), 2);
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "one row for the shared relative path");
    assert_eq!(files[0].show_profile_id, Some(links[0].id));
}

#[tokio::test]
async fn an_excluded_show_is_skipped_by_sonarr_import_and_preview() {
    let (app, _tmdb) = app().await;
    db::import_exclusions::exclude_show(&app.state.db, Some(63639), Some(280619), "The Expanse")
        .await
        .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 0, "{preview}");
    assert_eq!(preview["series"]["skipped"], 1, "{preview}");

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "series"), 0, "{run}");
    assert_eq!(run["series"]["skipped"], 1, "{run}");
    assert!(
        run["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("import exclusion list")),
        "{run}"
    );
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_sonarr_preview_and_run_skip_a_series_whose_folder_a_movie_uses() {
    let (app, _tmdb) = app().await;
    let library_id = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let root = db::root_folders::create_with_kind(&app.state.db, "/tv".into(), library_id, "show")
        .await
        .unwrap();
    db::entities::movies::ActiveModel {
        tmdb_id: Set(999999),
        title: Set("Legacy Movie".into()),
        sort_title: Set("legacy movie".into()),
        year: Set(2015),
        status: Set("released".into()),
        folder_name: Set("THE EXPANSE".into()),
        root_folder_id: Set(root.id),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    for action in ["preview", "run"] {
        let report = import(&app, id, action).await;
        assert_eq!(created(&report, "series"), 0, "{action}: {report}");
        assert_eq!(report["series"]["skipped"], 1, "{action}: {report}");
        assert!(
            report["notes"].as_array().unwrap().iter().any(|note| note
                .as_str()
                .unwrap()
                .contains("folder name is already used")),
            "{action}: {report}"
        );
    }
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_sonarr_import_skips_a_series_whose_folder_is_taken() {
    let (app, _tmdb) = app().await;
    let library_id = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let root = db::root_folders::create_with_kind(&app.state.db, "/tv".into(), library_id, "show")
        .await
        .unwrap();
    db::entities::shows::ActiveModel {
        tvdb_id: Set(Some(999999)),
        tmdb_id: Set(Some(999999)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Legacy Expanse".into()),
        sort_title: Set("legacy expanse".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("the expanse".into()),
        root_folder_id: Set(root.id),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let sonarr = MockServer::start().await;
    FakeSonarr::new().mount(&sonarr, 2).await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 0, "{preview}");
    assert_eq!(preview["series"]["skipped"], 1, "{preview}");
    assert!(
        preview["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("folder name is already used")),
        "{preview}"
    );
    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "series"), 0, "{run}");
    assert_eq!(run["series"]["skipped"], 1, "{run}");
    let stored = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].folder_name, "the expanse");
}

#[tokio::test]
async fn a_sonarr_import_skips_a_second_series_with_the_same_folder_name() {
    let (app, _tmdb) = app().await;
    let mut series: Vec<Value> = serde_json::from_str(SONARR_SERIES).unwrap();
    let mut second = series[0].clone();
    second["id"] = json!(8);
    second["tvdbId"] = json!(280620);
    second["tmdbId"] = json!(63640);
    second["title"] = json!("The Expanse Remake");
    second["sortTitle"] = json!("expanse remake");
    second["folder"] = json!("THE EXPANSE");
    second["path"] = json!("/tv/THE EXPANSE");
    second["folders"] = json!([{
        "language": { "id": 1, "name": "English" },
        "folder": "THE EXPANSE"
    }]);
    series.push(second);
    let sonarr = MockServer::start().await;
    FakeSonarr::new()
        .with("series", json!(series))
        .mount(&sonarr, 2)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;

    let preview = import(&app, id, "preview").await;
    assert_eq!(created(&preview, "series"), 1, "{preview}");
    assert_eq!(preview["series"]["skipped"], 1, "{preview}");
    assert!(
        preview["notes"].as_array().unwrap().iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("folder name is already used")),
        "{preview}"
    );
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());

    let run = import(&app, id, "run").await;
    assert_eq!(created(&run, "series"), 1, "{run}");
    assert_eq!(run["series"]["skipped"], 1, "{run}");
    let stored = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].folder_name, "The Expanse");
}

/// An exclusion stops a show from being added. One already in the library
/// still merges, as with movies (docs/14-compatibility.md, section C).
#[tokio::test]
async fn an_excluded_show_already_in_the_library_is_still_merged() {
    let (app, _tmdb) = app().await;
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    FakeSonarr::new().mount(&a, 1).await;
    let mut episodes_b: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes_b[0]["episodeFile"]["relativePath"] = json!("Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["path"] = json!("/tv/The Expanse/Season 1/uhd.mkv");
    episodes_b[0]["episodeFile"]["size"] = json!(9_000_000_000i64);
    FakeSonarr::new()
        .with_episodes(json!(episodes_b))
        .mount(&b, 2)
        .await;
    let source_a = add_sonarr_source(&app, "A", &a, None).await;
    let source_b = add_sonarr_source(&app, "B", &b, None).await;

    let first = import(&app, source_a, "run").await;
    assert_eq!(created(&first, "series"), 1, "{first}");
    db::import_exclusions::exclude_show(&app.state.db, Some(63639), Some(280619), "The Expanse")
        .await
        .unwrap();

    let preview = import(&app, source_b, "preview").await;
    assert_eq!(created(&preview, "series"), 0, "{preview}");
    assert_eq!(preview["series"]["matched"], 1, "{preview}");
    assert_eq!(preview["series"]["skipped"], 0, "{preview}");
    assert_eq!(preview["mergedShows"], json!(["The Expanse"]), "{preview}");

    let report = import(&app, source_b, "run").await;
    assert_eq!(created(&report, "series"), 0, "{report}");
    assert_eq!(report["series"]["matched"], 1, "{report}");
    assert_eq!(report["series"]["skipped"], 0, "{report}");
    assert_eq!(report["mergedShows"], json!(["The Expanse"]), "{report}");
    assert!(
        !report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("import exclusion list")),
        "{report}"
    );
    let shows = db::shows::list(&app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files.len(), 2, "the second source's file was adopted");
}

#[tokio::test]
async fn a_sonarr_connection_is_tested_without_being_saved() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(json_body(
            r#"{"appName":"Sonarr","instanceName":"Docker","version":"5.0.0.3041"}"#,
            200,
        ))
        .expect(1)
        .mount(&sonarr)
        .await;

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "kind": "sonarr", "url": sonarr.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["appName"], json!("Sonarr"));
    assert!(store::list(&app.state.db).await.unwrap().is_empty());
}

#[tokio::test]
async fn import_request_timeout_seconds_bounds_every_source_request() {
    let (app, _tmdb) = app().await;
    db::settings::set_i64(&app.state.db, "import.request_timeout_seconds", 1)
        .await
        .unwrap();
    let delay = Duration::from_millis(1_500);

    let slow_radarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(json_body(ROOT_FOLDERS, 200).set_delay(delay))
        .mount(&slow_radarr)
        .await;
    let radarr = add_source_extra(
        &app,
        "Slow Radarr",
        &slow_radarr,
        json!({ "resources": ["rootFolders"] }),
    )
    .await;
    let started = Instant::now();
    let (status, body) = app
        .owner(Method::POST, &format!("{SOURCES}/{radarr}/preview"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], json!("import_source_failed"));
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "radarr import waited {:?}",
        started.elapsed()
    );

    let slow_sonarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(json_body(SONARR_ROOT_FOLDERS, 200).set_delay(delay))
        .mount(&slow_sonarr)
        .await;
    let (status, source) = app
        .owner(
            Method::POST,
            SOURCES,
            Some(json!({
                "kind": "sonarr", "name": "Slow Sonarr", "url": slow_sonarr.uri(),
                "apiKey": KEY, "resources": ["rootFolders"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let sonarr = i32::try_from(source["id"].as_i64().unwrap()).unwrap();
    let started = Instant::now();
    let (status, body) = app
        .owner(Method::POST, &format!("{SOURCES}/{sonarr}/preview"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "sonarr import waited {:?}",
        started.elapsed()
    );

    let slow_prowlarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(json_body(PROWLARR_INDEXERS, 200).set_delay(delay))
        .mount(&slow_prowlarr)
        .await;
    let prowlarr = add_prowlarr_source(&app, "Slow Prowlarr", &slow_prowlarr).await;
    let started = Instant::now();
    let (status, body) = app
        .owner(Method::POST, &format!("{SOURCES}/{prowlarr}/preview"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "prowlarr import waited {:?}",
        started.elapsed()
    );

    let slow_radarr_status = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(json_body(STATUS, 200).set_delay(delay))
        .mount(&slow_radarr_status)
        .await;
    let started = Instant::now();
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "url": slow_radarr_status.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "radarr connection test waited {:?}",
        started.elapsed()
    );

    let slow_sonarr_status = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(
            json_body(
                r#"{"appName":"Sonarr","instanceName":"Docker","version":"5.0.0.3041"}"#,
                200,
            )
            .set_delay(delay),
        )
        .mount(&slow_sonarr_status)
        .await;
    let started = Instant::now();
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("{SOURCES}/test"),
            Some(json!({ "kind": "sonarr", "url": slow_sonarr_status.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        started.elapsed() < Duration::from_millis(1_400),
        "sonarr connection test waited {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn an_unreadable_source_key_is_flagged_and_running_asks_for_it_again() {
    let (app, _tmdb) = app().await;
    for (kind, name, url) in [
        ("radarr", "Radarr", "http://radarr:7878"),
        ("sonarr", "Sonarr", "http://sonarr:8989"),
        ("prowlarr", "Prowlarr", "http://prowlarr:9696"),
    ] {
        let body = json!({ "kind": kind, "name": name, "url": url, "apiKey": KEY });
        let (status, created) = app.owner(Method::POST, SOURCES, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["hasApiKey"], true, "{created}");
        assert_eq!(created["apiKeyMustBeReentered"], false, "{created}");
        assert!(!created.to_string().contains(KEY), "{created}");
        let id = i32::try_from(created["id"].as_i64().unwrap()).unwrap();
        make_key_unreadable(&app, id).await;

        let (status, listed) = app.owner(Method::GET, SOURCES, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let listed_text = listed.to_string();
        assert!(!listed_text.contains(KEY), "{listed}");
        assert!(!listed_text.contains("foreign-key"), "{listed}");
        assert!(!listed_text.contains("v1:"), "{listed}");
        let source = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["id"].as_i64() == Some(i64::from(id)))
            .unwrap();
        assert_eq!(source["hasApiKey"], false, "{source}");
        assert_eq!(source["apiKeyMustBeReentered"], true, "{source}");

        for action in ["preview", "run"] {
            let (status, reply) = app
                .owner(Method::POST, &format!("{SOURCES}/{id}/{action}"), None)
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{kind} {action}: {reply}");
            assert_eq!(reply["code"], "import_source_api_key_unreadable", "{reply}");
            let text = reply.to_string();
            assert!(text.contains("enter it again"), "{reply}");
            assert!(!text.contains(KEY), "{reply}");
            assert!(!text.contains("v1:"), "{reply}");
        }
        assert_eq!(last_import_at(&app, id).await, None);
    }
}

#[tokio::test]
async fn editing_a_source_keeps_its_order_and_import_map() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let other = MockServer::start().await;
    single(&fixture_profile(0), "/movies", "a.mkv", 1_000)
        .mount(&radarr, 2)
        .await;
    let a = add_source(&app, "A", &radarr, None).await;
    let b = add_source(&app, "B", &other, None).await;

    let (status, body) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/order"),
            Some(json!({ "ids": [b, a] })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let first = import(&app, a, "run").await;
    assert!(created(&first, "movies") > 0, "{first}");
    let rows_before = rows(&app).await;
    let before_position = store::find(&app.state.db, a)
        .await
        .unwrap()
        .unwrap()
        .position;
    let mut maps_before = Vec::new();
    for resource in RESOURCES {
        maps_before.push(store::map_for(&app.state.db, a, resource).await.unwrap());
    }
    let movie_map_before = store::map_for(&app.state.db, a, store::MOVIE)
        .await
        .unwrap();
    assert!(
        !movie_map_before.is_empty(),
        "the source must have map rows before the edit"
    );

    make_key_unreadable(&app, a).await;
    let (_, listed) = app.owner(Method::GET, SOURCES, None).await;
    let listed_a = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["id"].as_i64() == Some(i64::from(a)))
        .unwrap();
    assert_eq!(listed_a["apiKeyMustBeReentered"], true, "{listed_a}");

    let fresh_key = "fresh-source-key-0123456789";
    let (status, updated) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{a}"),
            Some(json!({ "name": "Renamed", "apiKey": fresh_key })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["id"], a, "{updated}");
    assert_eq!(updated["name"], "Renamed", "{updated}");
    assert_eq!(updated["position"], before_position, "{updated}");
    assert_eq!(updated["hasApiKey"], true, "{updated}");
    assert_eq!(updated["apiKeyMustBeReentered"], false, "{updated}");
    assert!(!updated.to_string().contains(fresh_key), "{updated}");
    assert_eq!(source_names(&app).await, ["B", "Renamed"]);

    let mut maps_after = Vec::new();
    for resource in RESOURCES {
        maps_after.push(store::map_for(&app.state.db, a, resource).await.unwrap());
    }
    assert_eq!(maps_after, maps_before, "the edit must keep the import map");

    let second = import(&app, a, "run").await;
    for (kind, count) in all_created(&second) {
        assert_eq!(count, 0, "{kind} created again after the edit: {second}");
    }
    assert_eq!(rows(&app).await, rows_before);
    assert!(last_import_at(&app, a).await.is_some());

    let (status, renamed_b) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{b}"),
            Some(json!({ "name": "B renamed" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed_b}");
    assert_eq!(renamed_b["hasApiKey"], true, "{renamed_b}");
    assert_eq!(renamed_b["apiKeyMustBeReentered"], false, "{renamed_b}");
    assert_eq!(source_names(&app).await, ["B renamed", "Renamed"]);
}

#[tokio::test]
async fn editing_a_source_validates_and_can_clear_optional_fields() {
    let (app, _tmdb) = app().await;
    let first_server = MockServer::start().await;
    let second_server = MockServer::start().await;
    let first = add_source_extra(
        &app,
        "First",
        &first_server,
        json!({ "remotePath": "/movies", "localPath": "/data/movies" }),
    )
    .await;
    let second = add_source(&app, "Second", &second_server, None).await;

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{first}"),
            Some(json!({ "url": second_server.uri(), "apiKey": KEY })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "import_source_url_taken", "{reply}");

    for (body, field) in [
        (json!({ "apiKey": "  " }), "apiKey"),
        (json!({ "name": "  " }), "name"),
        (json!({ "url": " " }), "url"),
        (json!({ "url": second_server.uri() }), "apiKey"),
        (json!({ "name": null }), "name"),
        (json!({ "url": null }), "url"),
        (json!({ "apiKey": null }), "apiKey"),
        (json!({ "resources": null }), "resources"),
        (
            json!({ "importQualityDefinitions": null }),
            "importQualityDefinitions",
        ),
        (json!({ "remotePath": null }), "remotePath"),
        (json!({ "resources": ["movies"] }), "resources"),
    ] {
        let (status, reply) = app
            .owner(Method::PATCH, &format!("{SOURCES}/{first}"), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field, "{reply}");
    }

    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/999999"),
            Some(json!({ "name": "Missing" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, profiles) = app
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
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{first}"),
            Some(json!({ "targetQualityProfileId": show_profile })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(
        reply["errors"][0]["field"], "targetQualityProfileId",
        "{reply}"
    );

    let (status, cleared) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{first}"),
            Some(json!({
                "remotePath": null,
                "localPath": null,
                "targetQualityProfileId": null
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert!(cleared["remotePath"].is_null(), "{cleared}");
    assert!(cleared["localPath"].is_null(), "{cleared}");
    assert!(cleared["targetQualityProfileId"].is_null(), "{cleared}");
    let (_, listed) = app.owner(Method::GET, SOURCES, None).await;
    assert_eq!(listed[0]["id"].as_i64(), Some(i64::from(first)));
    assert_eq!(listed[1]["id"].as_i64(), Some(i64::from(second)));
}

#[tokio::test]
async fn changing_a_source_url_needs_its_api_key() {
    let (app, _tmdb) = app().await;
    let server = MockServer::start().await;
    let attacker = MockServer::start().await;
    let id = add_source(&app, "Main", &server, None).await;
    let stored_url = server.uri();

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{id}"),
            Some(json!({ "url": attacker.uri() })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "apiKey", "{reply}");
    let stored = store::find(&app.state.db, id).await.unwrap().unwrap();
    assert_eq!(stored.url, stored_url);
    assert!(
        attacker.received_requests().await.unwrap().is_empty(),
        "the refused edit contacted the new URL"
    );

    let (status, same) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{id}"),
            Some(json!({ "url": format!(" {stored_url} ") })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["url"], stored_url, "{same}");

    let (status, moved) = app
        .owner(
            Method::PATCH,
            &format!("{SOURCES}/{id}"),
            Some(json!({ "url": attacker.uri(), "apiKey": "new-key" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["url"], attacker.uri(), "{moved}");
    assert_eq!(moved["hasApiKey"], true, "{moved}");
}

#[tokio::test]
async fn editing_a_source_while_it_runs_answers_import_running() {
    let (app, _tmdb) = app().await;
    let slow = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(json_body(ROOT_FOLDERS, 200).set_delay(Duration::from_millis(500)))
        .expect(1)
        .mount(&slow)
        .await;
    let id = add_source_extra(&app, "Slow", &slow, json!({ "resources": ["rootFolders"] })).await;
    let run_path = format!("{SOURCES}/{id}/run");
    let patch_path = format!("{SOURCES}/{id}");
    let edit = async {
        loop {
            if !slow.received_requests().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        app.owner(
            Method::PATCH,
            &patch_path,
            Some(json!({ "name": "Renamed" })),
        )
        .await
    };
    let ((run_status, run_report), (patch_status, patch_report)) =
        tokio::join!(app.owner(Method::POST, &run_path, None), edit,);
    assert_eq!(run_status, StatusCode::OK, "{run_report}");
    assert_eq!(patch_status, StatusCode::CONFLICT, "{patch_report}");
    assert_eq!(patch_report["code"], "import_running", "{patch_report}");
    let stored = store::find(&app.state.db, id).await.unwrap().unwrap();
    assert_eq!(stored.name, "Slow");
}

#[tokio::test]
async fn deleting_a_source_keeps_imported_data_and_reimport_creates_nothing() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    single(&fixture_profile(0), "/movies", "hd.mkv", 1_000)
        .mount(&radarr, 2)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;

    let first = import(&app, id, "run").await;
    assert!(created(&first, "movies") > 0, "{first}");
    let rows_before = rows(&app).await;

    let (status, body) = app
        .owner(Method::DELETE, &format!("{SOURCES}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(store::list(&app.state.db).await.unwrap().is_empty());
    assert!(
        store::map_for(&app.state.db, id, store::MOVIE)
            .await
            .unwrap()
            .is_empty(),
        "the source map goes with the source"
    );
    assert_eq!(rows(&app).await, rows_before, "imported rows stay");
    let (status, _) = app
        .owner(Method::DELETE, &format!("{SOURCES}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, source) = app
        .owner(
            Method::POST,
            SOURCES,
            Some(json!({
                "kind": "radarr", "name": "Main",
                "url": radarr.uri(), "apiKey": KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let new_id = i32::try_from(source["id"].as_i64().unwrap()).unwrap();
    let second = import(&app, new_id, "run").await;
    for (kind, count) in all_created(&second) {
        assert_eq!(
            count, 0,
            "{kind} was created again after re-adding: {second}"
        );
    }
    assert_eq!(rows(&app).await, rows_before);
    assert!(
        !store::map_for(&app.state.db, new_id, store::MOVIE)
            .await
            .unwrap()
            .is_empty(),
        "the new source maps the matching movie"
    );
}

#[tokio::test]
async fn a_failed_run_keeps_earlier_writes_and_a_preview_writes_none() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let profile = fixture_profile(0);
    let fake = single(&profile, "/movies", "hd.mkv", 1_000);
    let body_of = |endpoint: &str| {
        fake.0
            .iter()
            .find(|(name, _)| *name == endpoint)
            .unwrap()
            .1
            .clone()
    };
    for endpoint in ["rootfolder", "qualityprofile", "movie"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v3/{endpoint}")))
            .respond_with(json_body(&body_of(endpoint), 200))
            .expect(2)
            .mount(&radarr)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v3/downloadclient"))
        .respond_with(ResponseTemplate::new(500))
        .expect(2)
        .mount(&radarr)
        .await;
    let id = add_source_extra(
        &app,
        "Partial",
        &radarr,
        json!({
            "resources": ["rootFolders", "qualityProfiles", "movies", "downloadClients"],
        }),
    )
    .await;
    let before = rows(&app).await;
    let (_, before_preview) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=import_source.run_failed",
            None,
        )
        .await;
    assert_eq!(
        before_preview["total"], 0,
        "no failed run was recorded before the run"
    );

    let (status, body) = app
        .owner(Method::POST, &format!("{SOURCES}/{id}/preview"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], json!("import_source_failed"));
    assert_eq!(rows(&app).await, before, "a failed preview writes nothing");
    assert!(
        store::map_for(&app.state.db, id, store::ROOT_FOLDER)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(last_import_at(&app, id).await, None);
    let (_, after_preview) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=import_source.run_failed",
            None,
        )
        .await;
    assert_eq!(
        after_preview["total"], 0,
        "a failed preview wrote an audit row"
    );

    let (status, body) = app
        .owner(Method::POST, &format!("{SOURCES}/{id}/run"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], json!("import_source_failed"));
    assert_eq!(db::movies::list(&app.state.db).await.unwrap().len(), 1);
    assert!(
        !store::map_for(&app.state.db, id, store::MOVIE)
            .await
            .unwrap()
            .is_empty(),
        "writes made before the failure keep their map rows"
    );
    assert_eq!(rows(&app).await[0], 1, "the movie stays");
    assert_eq!(
        last_import_at(&app, id).await,
        None,
        "a failed run is not marked imported"
    );
    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=import_source.run_failed",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the audit log was not readable");
    let entries = audit["items"].as_array().unwrap();
    assert_eq!(
        entries.len(),
        1,
        "the failed run was not audited exactly once"
    );
    assert_eq!(
        entries[0]["targetKind"], "import_source",
        "the failed run audit target kind is wrong"
    );
    assert_eq!(
        entries[0]["targetId"],
        json!(id.to_string()),
        "the failed run audit target id is wrong"
    );
    assert_eq!(
        entries[0]["data"],
        json!({ "name": "Partial", "kind": "radarr", "code": "import_source_failed" }),
        "the failed run audit data is wrong"
    );
    if let Some(detail) = body["detail"].as_str().filter(|detail| !detail.is_empty()) {
        assert!(
            !audit.to_string().contains(detail),
            "the failure detail was audited"
        );
    }
}

#[tokio::test]
async fn a_movie_folder_that_climbs_out_of_the_root_is_skipped() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let profile = fixture_profile(0);
    let mut movie = matrix(&profile, "/movies", "a.mkv", 1);
    movie["folderName"] = json!("/movies/..");
    single(&profile, "/movies", "a.mkv", 1)
        .with("movie", json!([movie]))
        .mount(&radarr, 1)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let report = import(&app, id, "run").await;
    assert_eq!(report["movies"]["skipped"], 1, "{report}");
    assert_eq!(rows(&app).await[0], 0, "{report}");
}

#[tokio::test]
async fn a_movie_file_path_that_climbs_out_keeps_only_its_name() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let profile = fixture_profile(0);
    let mut movie = matrix(&profile, "/movies", "a.mkv", 1);
    movie["movieFile"]["relativePath"] = json!("../../etc/passwd");
    single(&profile, "/movies", "a.mkv", 1)
        .with("movie", json!([movie]))
        .mount(&radarr, 1)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let report = import(&app, id, "run").await;
    let movies = db::movies::list(&app.state.db).await.unwrap();
    let files = db::movies::files_of(&app.state.db, movies[0].model.id)
        .await
        .unwrap();
    assert_eq!(files[0].relative_path, "a.mkv", "{report}");
}

#[tokio::test]
async fn a_show_folder_that_climbs_out_of_the_root_is_skipped() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut series: Value = serde_json::from_str(SONARR_SERIES).unwrap();
    series[0]["folder"] = json!("..");
    FakeSonarr::new()
        .with("series", series)
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;
    let report = import(&app, id, "run").await;
    assert!(
        db::shows::list(&app.state.db).await.unwrap().is_empty(),
        "{report}"
    );
}

#[tokio::test]
async fn an_episode_file_path_that_climbs_out_uses_its_real_path() {
    let (app, _tmdb) = app().await;
    let sonarr = MockServer::start().await;
    let mut episodes: Vec<Value> = serde_json::from_str(SONARR_EPISODES).unwrap();
    episodes[0]["episodeFile"]["relativePath"] = json!("..\\..\\etc\\passwd");
    episodes[0]["episodeFile"]["path"] = json!("/tv/The Expanse/Season 1/a.mkv");
    FakeSonarr::new()
        .with_episodes(json!(episodes))
        .mount(&sonarr, 1)
        .await;
    let id = add_sonarr_source(&app, "Main", &sonarr, None).await;
    let report = import(&app, id, "run").await;
    let shows = db::shows::list(&app.state.db).await.unwrap();
    let files = db::shows::files_of(&app.state.db, shows[0].id)
        .await
        .unwrap();
    assert_eq!(files[0].relative_path, "Season 1/a.mkv", "{report}");
}

#[tokio::test]
async fn an_unsafe_root_folder_is_not_added() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    let folder = |id: i32, path: &str| {
        json!({ "path": path, "accessible": true, "freeSpace": 1,
                "unmappedFolders": [], "id": id })
    };
    single(&fixture_profile(0), "/movies", "a.mkv", 1)
        .with(
            "rootfolder",
            json!([
                folder(1, "/movies"),
                folder(2, "/"),
                folder(3, "/data/../etc"),
                folder(4, "relative"),
                folder(5, "/movies/4k"),
            ]),
        )
        .mount(&radarr, 1)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let report = import(&app, id, "run").await;
    let folders = db::root_folders::list(&app.state.db).await.unwrap();
    let paths: Vec<&str> = folders.iter().map(|row| row.path.as_str()).collect();
    assert_eq!(paths, ["/movies"], "{report}");
    assert_eq!(report["rootFolders"]["skipped"], 4, "{report}");
}

#[tokio::test]
async fn concurrent_imports_do_not_add_overlapping_root_folders() {
    let (app, _tmdb) = app().await;
    let first_server = MockServer::start().await;
    let second_server = MockServer::start().await;
    for (server, root) in [(&first_server, "/movies"), (&second_server, "/movies/4k")] {
        let folders = format!(
            r#"[{{"path":"{root}","accessible":true,"freeSpace":1,"unmappedFolders":[],"id":1}}]"#
        );
        Mock::given(method("GET"))
            .and(path("/api/v3/rootfolder"))
            .respond_with(json_body(&folders, 200))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/qualitydefinition"))
            .respond_with(json_body(DEFINITIONS, 200))
            .expect(1)
            .mount(server)
            .await;
    }
    let first = add_source_extra(
        &app,
        "First",
        &first_server,
        json!({ "resources": ["rootFolders"] }),
    )
    .await;
    let second = add_source_extra(
        &app,
        "Second",
        &second_server,
        json!({ "resources": ["rootFolders"] }),
    )
    .await;

    // Hold the write lock so both runs reach their root folder transaction
    // before either can list the root folders.
    let guard = db::begin_immediate(&app.state.db).await.unwrap();
    let (first_subscriber, mut first_begins) = begin_watcher();
    let (second_subscriber, mut second_begins) = begin_watcher();
    let first_task = {
        let router = app.router.clone();
        let cookie = app.owner.clone();
        tokio::spawn(async move {
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("{SOURCES}/{first}/run"))
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap();
            router
                .oneshot(request)
                .with_subscriber(first_subscriber)
                .await
                .unwrap()
        })
    };
    let second_task = {
        let router = app.router.clone();
        let cookie = app.owner.clone();
        tokio::spawn(async move {
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("{SOURCES}/{second}/run"))
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap();
            router
                .oneshot(request)
                .with_subscriber(second_subscriber)
                .await
                .unwrap()
        })
    };
    wait_for_begin(&mut first_begins).await;
    wait_for_begin(&mut second_begins).await;
    guard.commit().await.unwrap();

    let (first_reply, second_reply) = tokio::join!(first_task, second_task);
    let mut reports = Vec::new();
    for reply in [first_reply.unwrap(), second_reply.unwrap()] {
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert_eq!(status, StatusCode::OK, "{body}");
        reports.push(body);
    }
    let created: u64 = reports
        .iter()
        .map(|report| report["rootFolders"]["created"].as_u64().unwrap())
        .sum();
    let skipped: u64 = reports
        .iter()
        .map(|report| report["rootFolders"]["skipped"].as_u64().unwrap())
        .sum();
    assert_eq!(created, 1, "{reports:?}");
    assert_eq!(skipped, 1, "{reports:?}");
    assert!(
        reports.iter().any(|report| report["notes"]
            .to_string()
            .contains("overlaps another root folder")),
        "{reports:?}"
    );
    let roots = db::root_folders::list(&app.state.db).await.unwrap();
    assert_eq!(roots.len(), 1);
}

#[tokio::test]
async fn an_import_adds_root_folders_only_with_the_settings_permission() {
    let (app, _tmdb) = app().await;
    let radarr = MockServer::start().await;
    single(&fixture_profile(0), "/movies", "a.mkv", 1)
        .mount(&radarr, 2)
        .await;
    let id = add_source(&app, "Main", &radarr, None).await;
    let run = format!("{SOURCES}/{id}/run");
    for (email, permissions, expected) in [
        ("import@example.com", &["import:run"][..], 0),
        (
            "admin@example.com",
            &["import:run", "settings:manage"][..],
            1,
        ),
    ] {
        let (_, cookie, _) = app.member(email, permissions).await;
        let (status, _, report) = app.send(Method::POST, &run, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let folders = db::root_folders::list(&app.state.db).await.unwrap();
        assert_eq!(folders.len(), expected, "{email}: {report}");
    }
}
