use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, Set};
use db::entities::{role_permissions, roles, shows, user_role_libraries, user_roles};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use tower::ServiceExt;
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

    /// A user whose role grants `permissions` only in `library_ids`.
    async fn member_in_libraries(
        &self,
        email: &str,
        permissions: &[&str],
        library_ids: &[i32],
    ) -> (String, String, i32) {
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
            all_libraries: Set(false),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for library_id in library_ids {
            user_role_libraries::ActiveModel {
                user_id: Set(user_id.clone()),
                role_id: Set(role.id),
                library_id: Set(*library_id),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        (user_id, cookie.unwrap(), role.id)
    }
}

const MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");

const LIBRARY: &str = "/api/v1/library";
const KEY: &str = "fixture-key-0123456789abcdef";

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

/// The Matrix fixture, changed to another movie.
fn movie_json(id: i64, title: &str, date: &str, imdb: &str) -> String {
    let mut movie: Value = serde_json::from_str(MOVIE).unwrap();
    movie["id"] = json!(id);
    movie["title"] = json!(title);
    movie["original_title"] = json!(title);
    movie["release_date"] = json!(date);
    movie["imdb_id"] = json!(imdb);
    movie["belongs_to_collection"] = Value::Null;
    movie.to_string()
}

fn result(id: i64, title: &str, date: &str) -> Value {
    json!({ "id": id, "title": title, "original_title": title, "overview": "",
            "release_date": date, "poster_path": null })
}

async fn details(server: &MockServer, id: i64, body: String) {
    Mock::given(method("GET"))
        .and(path(format!("/3/movie/{id}")))
        .respond_with(json_body(&body, 200))
        .mount(server)
        .await;
}

async fn search(server: &MockServer, query: &str, results: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .and(query_param("query", query))
        .respond_with(json_body(
            &json!({ "page": 1, "results": results, "total_pages": 1, "total_results": 0 })
                .to_string(),
            200,
        ))
        .mount(server)
        .await;
}

/// TMDB with The Matrix, Dune (two of that name), Alien and a title that
/// matches nothing.
async fn tmdb(server: &MockServer) {
    details(server, 603, MOVIE.to_owned()).await;
    details(
        server,
        438631,
        movie_json(438631, "Dune", "2021-09-15", "tt1160419"),
    )
    .await;
    details(
        server,
        348,
        movie_json(348, "Alien", "1979-05-25", "tt0078748"),
    )
    .await;
    search(
        server,
        "The Matrix",
        vec![
            result(603, "The Matrix", "1999-03-30"),
            result(604, "The Matrix Reloaded", "2003-05-15"),
        ],
    )
    .await;
    search(
        server,
        "Dune",
        vec![
            result(841, "Dune", "1984-12-14"),
            result(438631, "Dune", "2021-09-15"),
        ],
    )
    .await;
    search(
        server,
        "Mystery Film",
        vec![result(1, "Mystery Film", "2011-01-01")],
    )
    .await;
}

fn write(root: &Path, relative: &str, bytes: usize) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

/// A tree named with Radarr's default templates.
fn tree(root: &Path) {
    write(
        root,
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        3000,
    );
    write(
        root,
        "The Matrix (1999)/The Matrix (1999) Bluray-720p.mkv",
        1000,
    );
    write(root, "The Matrix (1999)/poster.jpg", 50);
    write(root, "The Matrix (1999)/The Matrix (1999)-sample.mkv", 10);
    write(root, "The Matrix (1999)/Sample/sample.mkv", 10);
    write(root, "The Matrix (1999)/Extras/making of.mkv", 500);
    write(root, "Dune (2021)/Dune (2021) WEBDL-1080p.mkv", 2000);
    write(
        root,
        "Alien (1979) {tmdb-348}/Alien (1979) Bluray-1080p.mkv",
        1500,
    );
    write(root, "Mystery Film (2010)/Mystery Film (2010).mkv", 800);
    write(root, "Empty (2000)/readme.txt", 5);
}

/// Every path under `root` with size, modification time and, for files,
/// the full contents: the byte-identical guarantee adoption makes is
/// about the bytes, so the snapshot must compare them, not just sizes
/// and times. A directory's modification time is not recorded: Windows
/// updates it lazily after a child changes, so it is not evidence that a
/// file changed.
fn snapshot(root: &Path) -> Vec<(String, u64, std::time::SystemTime, Vec<u8>)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64, std::time::SystemTime, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            let name = entry
                .path()
                .strip_prefix(root)
                .unwrap()
                .display()
                .to_string();
            let (modified, contents) = if meta.is_dir() {
                (std::time::UNIX_EPOCH, Vec::new())
            } else {
                (meta.modified().unwrap(), fs::read(entry.path()).unwrap())
            };
            out.push((name, meta.len(), modified, contents));
            if meta.is_dir() {
                walk(&entry.path(), root, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

struct Library {
    app: App,
    root: i64,
    hd: i64,
    show_profile: i64,
    show_root: i64,
    dir: TempDir,
    show_dir: TempDir,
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
    let show_dir = tempfile::tempdir().unwrap();
    let (status, show_root) = app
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
    let show_profile = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["mediaKind"] == "show" && p["name"] == "Any")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    Library {
        root: root["id"].as_i64().unwrap(),
        hd,
        show_profile,
        show_root: show_root["id"].as_i64().unwrap(),
        app,
        dir,
        show_dir,
    }
}

async fn scan(lib: &Library) -> Value {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/scan"),
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

fn folder<'a>(scan: &'a Value, name: &str) -> &'a Value {
    scan["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["folderName"] == name)
        .unwrap_or_else(|| panic!("{name} is not listed in {scan}"))
}

fn adopt_body(lib: &Library, movies: Value) -> Value {
    json!({ "rootFolderId": lib.root, "qualityProfileIds": [lib.hd], "movies": movies })
}

#[tokio::test]
async fn a_fixture_tree_with_radarr_naming_is_matched_completely() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());

    let reply = scan(&lib).await;
    assert_eq!(reply["folders"].as_array().unwrap().len(), 5);

    let matrix = folder(&reply, "The Matrix (1999)");
    assert_eq!(matrix["status"], "matched");
    assert_eq!(matrix["tmdbId"], 603);
    assert_eq!(matrix["title"], "The Matrix");
    assert_eq!(matrix["year"], 1999);
    // Largest first; sample, extras and the poster are not listed.
    let files: Vec<_> = matrix["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["relativePath"].as_str().unwrap())
        .collect();
    assert_eq!(
        files,
        [
            "The Matrix (1999) Bluray-1080p.mkv",
            "The Matrix (1999) Bluray-720p.mkv"
        ]
    );

    let dune = folder(&reply, "Dune (2021)");
    assert_eq!(
        (dune["status"].as_str(), dune["tmdbId"].as_i64()),
        (Some("matched"), Some(438631))
    );
    // The id tag decides, without a text search.
    let alien = folder(&reply, "Alien (1979) {tmdb-348}");
    assert_eq!(
        (alien["status"].as_str(), alien["tmdbId"].as_i64()),
        (Some("matched"), Some(348))
    );
    assert_eq!(alien["title"], "Alien");
}

#[tokio::test]
async fn a_folder_without_a_confident_match_is_reported_and_not_guessed() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());

    let reply = scan(&lib).await;
    let mystery = folder(&reply, "Mystery Film (2010)");
    assert_eq!(mystery["status"], "unmatched");
    assert_eq!(mystery["tmdbId"], Value::Null);
    assert_eq!(folder(&reply, "Empty (2000)")["status"], "noVideo");
}

#[tokio::test]
async fn adoption_changes_nothing_on_disk_and_a_second_scan_lists_nothing_new() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let before = snapshot(lib.dir.path());

    let reply = scan(&lib).await;
    let items: Vec<Value> = reply["folders"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["status"] == "matched")
        .map(|f| json!({ "folderName": f["folderName"], "tmdbId": f["tmdbId"] }))
        .collect();
    assert_eq!(items.len(), 3);
    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(&lib, json!(items))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    assert_eq!(adopted["adopted"].as_array().unwrap().len(), 3);

    assert_eq!(snapshot(lib.dir.path()), before);

    // Again: only the folders that were never adopted are left.
    let again = scan(&lib).await;
    let left: Vec<_> = again["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["folderName"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["Empty (2000)", "Mystery Film (2010)"]);
}

#[tokio::test]
async fn adopted_movies_keep_their_folder_name_and_files() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                &lib,
                json!([
                    { "folderName": "The Matrix (1999)", "tmdbId": 603 },
                    { "folderName": "Alien (1979) {tmdb-348}", "tmdbId": 348 }
                ]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let matrix_id = adopted["adopted"][0]["movieId"].as_i64().unwrap();
    assert_eq!(adopted["adopted"][0]["fileCount"], 2);

    let (_, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{matrix_id}"), None)
        .await;
    assert_eq!(movie["folderName"], "The Matrix (1999)");
    assert_eq!(movie["title"], "The Matrix");
    assert_eq!(movie["monitored"], true);
    let (_, alien) = lib.app.owner(Method::GET, "/api/v1/movies", None).await;
    let alien = alien
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tmdbId"] == 348)
        .unwrap();
    // The folder name is the one on disk, not the template's.
    assert_eq!(alien["folderName"], "Alien (1979) {tmdb-348}");

    let (_, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{matrix_id}/files"),
            None,
        )
        .await;
    let files = files.as_array().unwrap();
    assert_eq!(files.len(), 2);
    let main = files
        .iter()
        .find(|f| f["relativePath"] == "The Matrix (1999) Bluray-1080p.mkv")
        .unwrap();
    assert_eq!(main["managed"], true);
    assert_eq!(main["size"], 3000);
    // Radarr ids: Bluray-1080p is 7, Bluray-720p is 6.
    assert_eq!(main["qualityId"], 7);
    assert_eq!(movie["profiles"][0]["fileId"], main["id"]);
    let other = files
        .iter()
        .find(|f| f["relativePath"] == "The Matrix (1999) Bluray-720p.mkv")
        .unwrap();
    assert_eq!(other["managed"], false);
    assert_eq!(other["qualityId"], 6);

    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let added: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "movie.added")
        .collect();
    assert_eq!(added.len(), 2);
    for event in &added {
        assert_eq!(event.payload["rootFolderId"], lib.root);
        assert_eq!(event.payload["libraryId"], json!(library_id));
        let movie_id = event.payload["movieId"].as_i64().unwrap();
        assert_eq!(event.dedupe_key, Some(format!("movie:{movie_id}")));
        assert_ne!(event.actor, "system");
    }
    let matrix = added
        .iter()
        .find(|event| event.payload["tmdbId"] == 603)
        .expect("adopted Matrix event");
    assert_eq!(matrix.payload["title"], "The Matrix");
    assert_eq!(matrix.payload["year"], 1999);
}

async fn rescan(lib: &Library) -> Value {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/rescan"),
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

async fn adopt_matrix(lib: &Library) -> i64 {
    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                lib,
                json!([{ "folderName": "The Matrix (1999)", "tmdbId": 603 }]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    adopted["adopted"][0]["movieId"].as_i64().unwrap()
}

async fn movie_files(lib: &Library, movie_id: i64) -> Vec<Value> {
    let (_, files) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/files"),
            None,
        )
        .await;
    files.as_array().unwrap().clone()
}

#[tokio::test]
async fn a_scan_ignores_and_removes_stale_temporary_files() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let stale = "The Matrix (1999)/.The Matrix (1999) Bluray-1080p.mkv.unseenarr.tmp";
    write(lib.dir.path(), stale, 100);
    let subtitle_stale = "The Matrix (1999)/.The Matrix (1999) Bluray-1080p.en.srt.unseenarr.tmp";
    write(lib.dir.path(), subtitle_stale, 20);
    let foreign_hidden = "The Matrix (1999)/.something.tmp";
    write(lib.dir.path(), foreign_hidden, 30);
    let foreign_import = "The Matrix (1999)/.name.123.import.tmp";
    write(lib.dir.path(), foreign_import, 40);

    let reply = scan(&lib).await;

    let matrix = folder(&reply, "The Matrix (1999)");
    let files: Vec<_> = matrix["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["relativePath"].as_str().unwrap())
        .collect();
    assert_eq!(
        files,
        [
            "The Matrix (1999) Bluray-1080p.mkv",
            "The Matrix (1999) Bluray-720p.mkv"
        ]
    );
    assert!(!lib.dir.path().join(stale).exists());
    assert!(!lib.dir.path().join(subtitle_stale).exists());
    assert!(lib.dir.path().join(foreign_hidden).exists());
    assert!(lib.dir.path().join(foreign_import).exists());
}

#[tokio::test]
async fn a_rescan_removes_a_stale_temporary_file_without_adding_a_file() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;
    let stale = "The Matrix (1999)/.The Matrix (1999) Bluray-1080p.mkv.unseenarr.tmp";
    write(lib.dir.path(), stale, 100);
    let foreign_hidden = "The Matrix (1999)/.something.tmp";
    write(lib.dir.path(), foreign_hidden, 30);
    let foreign_import = "The Matrix (1999)/.name.123.import.tmp";
    write(lib.dir.path(), foreign_import, 40);

    let summary = rescan(&lib).await;

    assert_eq!(summary["filesAdded"], 0);
    assert_eq!(summary["filesRemoved"], 0);
    assert!(!lib.dir.path().join(stale).exists());
    assert!(lib.dir.path().join(foreign_hidden).exists());
    assert!(lib.dir.path().join(foreign_import).exists());
    assert_eq!(movie_files(&lib, movie_id).await.len(), 2);
}

#[tokio::test]
async fn a_rescan_forgets_a_file_deleted_from_disk() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;

    fs::remove_file(
        lib.dir
            .path()
            .join("The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv"),
    )
    .unwrap();
    let summary = rescan(&lib).await;
    assert_eq!(summary["moviesScanned"], 1);
    assert_eq!(summary["moviesSkipped"], 0);
    assert_eq!(summary["filesRemoved"], 1);
    assert_eq!(summary["filesAdded"], 0);

    // The profile has no file any more, so the movie is wanted again; the
    // unmanaged 720p file stays stored.
    let (status, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{movie}");
    assert_eq!(movie["profiles"][0]["fileId"], Value::Null);
    let files = movie_files(&lib, movie_id).await;
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0]["relativePath"],
        "The Matrix (1999) Bluray-720p.mkv"
    );
    assert_eq!(files[0]["managed"], false);
}

#[tokio::test]
async fn a_rescan_stores_the_new_size_of_a_replaced_file() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;
    let before = movie_files(&lib, movie_id).await;
    let main_before = before
        .iter()
        .find(|f| f["managed"] == true)
        .unwrap()
        .clone();

    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        9000,
    );
    let summary = rescan(&lib).await;
    assert_eq!(summary["filesUpdated"], 1);
    assert_eq!(summary["filesRemoved"], 0);
    assert_eq!(summary["filesAdded"], 0);

    let after = movie_files(&lib, movie_id).await;
    let main = after.iter().find(|f| f["managed"] == true).unwrap();
    assert_eq!(main["id"], main_before["id"]);
    assert_eq!(main["size"], 9000);
}

#[tokio::test]
async fn a_rescan_matches_a_renamed_replacement_to_the_empty_profile() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;

    fs::remove_file(
        lib.dir
            .path()
            .join("The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv"),
    )
    .unwrap();
    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p REPLACED.mkv",
        4000,
    );
    let summary = rescan(&lib).await;
    assert_eq!(summary["filesRemoved"], 1);
    assert_eq!(summary["filesAdded"], 1);
    assert_eq!(summary["filesMatched"], 1);

    let files = movie_files(&lib, movie_id).await;
    let main = files.iter().find(|f| f["managed"] == true).unwrap();
    assert_eq!(
        main["relativePath"],
        "The Matrix (1999) Bluray-1080p REPLACED.mkv"
    );
    assert_eq!(main["size"], 4000);
}

/// Whether `dir` treats two names that differ only in case as one path.
fn case_insensitive_filesystem(dir: &Path) -> bool {
    let lower = dir.join("unseenarr-case-probe");
    let upper = dir.join("UNSEENARR-CASE-PROBE");
    fs::write(&lower, b"probe").unwrap();
    let same = fs::metadata(&upper).is_ok();
    fs::remove_file(&lower).unwrap();
    same
}

#[tokio::test]
async fn a_rescan_updates_the_stored_path_of_a_case_only_rename() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    if !case_insensitive_filesystem(lib.dir.path()) {
        return;
    }
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;
    let before = movie_files(&lib, movie_id).await;
    let main_id = before.iter().find(|file| file["managed"] == true).unwrap()["id"].clone();
    let movie_dir = lib.dir.path().join("The Matrix (1999)");
    fs::rename(
        movie_dir.join("The Matrix (1999) Bluray-1080p.mkv"),
        movie_dir.join("case-rename.mkv"),
    )
    .unwrap();
    fs::rename(
        movie_dir.join("case-rename.mkv"),
        movie_dir.join("THE MATRIX (1999) BLURAY-1080P.MKV"),
    )
    .unwrap();

    let summary = rescan(&lib).await;

    assert_eq!(summary["filesAdded"], 0);
    assert_eq!(summary["filesRemoved"], 0);
    assert_eq!(summary["filesUpdated"], 1);
    let files = movie_files(&lib, movie_id).await;
    assert_eq!(files.len(), 2);
    let main = files.iter().find(|file| file["managed"] == true).unwrap();
    assert_eq!(main["id"], main_id);
    assert_eq!(main["relativePath"], "THE MATRIX (1999) BLURAY-1080P.MKV");
    assert!(
        files
            .iter()
            .all(|file| file["relativePath"] != "The Matrix (1999) Bluray-1080p.mkv")
    );
}

#[tokio::test]
async fn a_rescan_rolls_back_the_new_file_when_attaching_it_fails_and_repairs_on_the_next_run() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;
    fs::remove_file(
        lib.dir
            .path()
            .join("The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv"),
    )
    .unwrap();
    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p REPLACED.mkv",
        4000,
    );
    lib.app
        .state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_movie_file_attach \
             BEFORE UPDATE OF movie_profile_id ON movie_files \
             WHEN NEW.movie_profile_id IS NOT NULL \
             BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
        )
        .await
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/rescan"),
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    let files = movie_files(&lib, movie_id).await;
    assert!(
        files
            .iter()
            .all(|file| file["relativePath"] != "The Matrix (1999) Bluray-1080p REPLACED.mkv"),
        "the new file was rolled back with its attachment: {files:?}"
    );
    let (_, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(movie["profiles"][0]["fileId"], Value::Null);

    lib.app
        .state
        .db
        .execute_unprepared("DROP TRIGGER fail_movie_file_attach")
        .await
        .unwrap();
    let summary = rescan(&lib).await;
    assert_eq!(summary["filesAdded"], 1);
    assert_eq!(summary["filesMatched"], 1);
    let files = movie_files(&lib, movie_id).await;
    let main = files.iter().find(|file| file["managed"] == true).unwrap();
    assert_eq!(
        main["relativePath"],
        "The Matrix (1999) Bluray-1080p REPLACED.mkv"
    );
}

#[tokio::test]
async fn a_rescan_keeps_two_files_that_differ_only_in_case_on_a_case_sensitive_filesystem() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    if case_insensitive_filesystem(lib.dir.path()) {
        return;
    }
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/THE MATRIX (1999) BLURAY-1080P.MKV",
        4000,
    );

    let summary = rescan(&lib).await;

    assert_eq!(summary["filesAdded"], 1);
    assert_eq!(summary["filesRemoved"], 0);
    assert_eq!(summary["filesMatched"], 0);
    let files = movie_files(&lib, movie_id).await;
    assert_eq!(files.len(), 3);
    let paths: Vec<&str> = files
        .iter()
        .map(|file| file["relativePath"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"The Matrix (1999) Bluray-1080p.mkv"));
    assert!(paths.contains(&"THE MATRIX (1999) BLURAY-1080P.MKV"));
}

#[tokio::test]
async fn a_new_file_is_unmanaged_while_its_profile_has_a_file() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;

    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Directors Cut.mkv",
        500,
    );
    let summary = rescan(&lib).await;
    assert_eq!(summary["filesAdded"], 1);
    assert_eq!(summary["filesMatched"], 0);

    let files = movie_files(&lib, movie_id).await;
    let extra = files
        .iter()
        .find(|f| f["relativePath"] == "The Matrix (1999) Directors Cut.mkv")
        .unwrap();
    assert_eq!(extra["managed"], false);
}

#[tokio::test]
async fn a_rescan_skips_a_movie_whose_folder_is_gone_and_keeps_its_files() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;

    fs::remove_dir_all(lib.dir.path().join("The Matrix (1999)")).unwrap();
    let summary = rescan(&lib).await;
    assert_eq!(summary["moviesScanned"], 0);
    assert_eq!(summary["moviesSkipped"], 1);
    assert_eq!(summary["filesRemoved"], 0);
    assert_eq!(movie_files(&lib, movie_id).await.len(), 2);
}

#[tokio::test]
async fn a_rescan_records_a_sidecar_subtitle_added_by_hand() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let movie_id = adopt_matrix(&lib).await;

    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.en.srt",
        12,
    );
    rescan(&lib).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/subtitles"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["subtitles"].as_array().unwrap().len(), 1);
    assert_eq!(reply["subtitles"][0]["language"], "en");
    assert_eq!(reply["subtitles"][0]["kind"], "normal");
    assert_eq!(
        reply["subtitles"][0]["relativePath"],
        "The Matrix (1999) Bluray-1080p.en.srt"
    );
    assert_eq!(reply["subtitles"][0]["provider"], Value::Null);
}

#[tokio::test]
async fn a_scan_does_not_list_a_folder_of_a_movie_the_library_has_under_another_name() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    // Dune is known as `Dune 2021`; the folder `Dune (2021)` is a second
    // folder for the same movie.
    write(lib.dir.path(), "Dune 2021/Dune.mkv", 100);
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                &lib,
                json!([{ "folderName": "Dune 2021", "tmdbId": 438631 }]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let reply = scan(&lib).await;
    let dune = folder(&reply, "Dune (2021)");
    assert_eq!(dune["status"], "duplicate");
    assert_eq!(dune["tmdbId"], 438631);
}

#[tokio::test]
async fn adopt_reports_each_folder_it_cannot_adopt_and_adopts_the_rest() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    Mock::given(method("GET"))
        .and(path("/3/movie/999999"))
        .respond_with(json_body(
            r#"{"status_code":34,"status_message":"not found"}"#,
            404,
        ))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    tree(lib.dir.path());
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                &lib,
                json!([
                    { "folderName": "Dune (2021)", "tmdbId": 438631 },
                    { "folderName": "../escape", "tmdbId": 603 },
                    { "folderName": "Nowhere (1999)", "tmdbId": 603 },
                    { "folderName": "Empty (2000)", "tmdbId": 603 },
                    { "folderName": "Mystery Film (2010)", "tmdbId": 999999 },
                    { "folderName": "The Matrix (1999)", "tmdbId": 438631 },
                ]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["adopted"].as_array().unwrap().len(), 1);
    let codes: Vec<_> = reply["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["folderName"].as_str().unwrap(),
                f["code"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            ("../escape", "folder_not_found"),
            ("Nowhere (1999)", "folder_not_found"),
            ("Empty (2000)", "no_video_file"),
            ("Mystery Film (2010)", "tmdb_not_found"),
            ("The Matrix (1999)", "movie_exists"),
        ]
    );
}

#[tokio::test]
async fn bad_requests_are_rejected() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/scan"),
            Some(json!({ "rootFolderId": 999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/rescan"),
            Some(json!({ "rootFolderId": 999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    for (field, body) in [
        (
            "qualityProfileIds",
            json!({ "rootFolderId": lib.root, "qualityProfileIds": [], "movies": [] }),
        ),
        (
            "minimumAvailability",
            json!({ "rootFolderId": lib.root, "qualityProfileIds": [lib.hd],
                    "minimumAvailability": "never", "movies": [] }),
        ),
        (
            "rootFolderId",
            json!({ "rootFolderId": 999, "qualityProfileIds": [lib.hd], "movies": [] }),
        ),
    ] {
        let (status, reply) = lib
            .app
            .owner(Method::POST, &format!("{LIBRARY}/adopt"), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
    }
}

#[tokio::test]
async fn scan_and_adopt_refuse_a_root_folder_of_the_other_kind() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    for (path, body) in [
        ("scan", json!({ "rootFolderId": lib.show_root })),
        (
            "adopt",
            json!({
                "rootFolderId": lib.show_root,
                "qualityProfileIds": [lib.hd],
                "movies": []
            }),
        ),
        ("rescan", json!({ "rootFolderId": lib.show_root })),
        ("shows/scan", json!({ "rootFolderId": lib.root })),
        (
            "shows/adopt",
            json!({
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.show_profile],
                "shows": []
            }),
        ),
    ] {
        let (status, reply) = lib
            .app
            .owner(Method::POST, &format!("{LIBRARY}/{path}"), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {reply}");
        assert_eq!(reply["errors"][0]["field"], "rootFolderId", "{path}");
    }
}

#[tokio::test]
async fn scan_without_a_tmdb_key_is_a_409() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let (_, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": dir.path().to_str().unwrap() })),
        )
        .await;
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/scan"),
            Some(json!({ "rootFolderId": root["id"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "tmdb_not_configured");
}

#[tokio::test]
async fn scan_and_adopt_need_import_run() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    let (_, user, _) = lib
        .app
        .member(
            "adder@example.com",
            &["library:add", "library:read", "settings:manage"],
        )
        .await;
    for path in ["scan", "adopt", "rescan", "shows/scan", "shows/adopt"] {
        let (status, _, reply) = lib
            .app
            .send(
                Method::POST,
                &format!("{LIBRARY}/{path}"),
                Some(&user),
                Some(json!({ "rootFolderId": lib.root })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply["requiredPermission"], "import:run");
    }
    let (_, runner, _) = lib.app.member("runner@example.com", &["import:run"]).await;
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            &format!("{LIBRARY}/scan"),
            Some(&runner),
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

fn tv_result(id: i64, title: &str, date: &str) -> Value {
    json!({ "id": id, "name": title, "original_name": title, "overview": "",
            "first_air_date": date, "poster_path": null })
}

fn tv_episode(id: i64, number: i64, name: &str, date: &str) -> Value {
    json!({ "id": id, "episode_number": number, "name": name, "overview": "",
            "air_date": date, "runtime": 45 })
}

async fn tv_search(server: &MockServer, query: &str, results: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .and(query_param("query", query))
        .respond_with(json_body(
            &json!({ "page": 1, "results": results, "total_pages": 1, "total_results": 0 })
                .to_string(),
            200,
        ))
        .mount(server)
        .await;
}

/// One show on the mock TMDB, with the given seasons and episodes.
async fn mount_show(
    server: &MockServer,
    id: i64,
    title: &str,
    tvdb: i64,
    seasons: &[(i64, Vec<Value>)],
) {
    let details = json!({
        "id": id,
        "name": title,
        "original_name": title,
        "overview": "A show for tests.",
        "first_air_date": "2020-01-01",
        "poster_path": null,
        "status": "Ended",
        "episode_run_time": [45],
        "networks": [],
        "genres": [],
        "external_ids": { "imdb_id": format!("tt{id:07}"), "tvdb_id": tvdb },
        "seasons": seasons
            .iter()
            .map(|(number, _)| json!({ "season_number": number, "name": format!("Season {number}") }))
            .collect::<Vec<_>>(),
    });
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{id}")))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json_body(&details.to_string(), 200))
        .mount(server)
        .await;
    for (number, episodes) in seasons {
        let body = json!({ "season_number": number, "episodes": episodes });
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{id}/season/{number}")))
            .respond_with(json_body(&body.to_string(), 200))
            .mount(server)
            .await;
    }
}

/// One anime show on the mock TMDB, for the proposed series type.
async fn mount_anime_show(server: &MockServer) {
    let details = json!({
        "id": 1003,
        "name": "Anime Show",
        "original_name": "Anime Show",
        "original_language": "ja",
        "overview": "A show for tests.",
        "first_air_date": "2020-01-01",
        "poster_path": null,
        "status": "Ended",
        "episode_run_time": [45],
        "networks": [],
        "genres": [{ "id": 16, "name": "Animation" }],
        "keywords": { "results": [] },
        "external_ids": { "imdb_id": "tt0001003", "tvdb_id": 2003 },
        "seasons": [{ "season_number": 1, "name": "Season 1" }],
    });
    Mock::given(method("GET"))
        .and(path("/3/tv/1003"))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json_body(&details.to_string(), 200))
        .mount(server)
        .await;
    let episodes = json!({
        "season_number": 1,
        "episodes": [tv_episode(301, 1, "Pilot", "2020-01-01")],
    });
    Mock::given(method("GET"))
        .and(path("/3/tv/1003/season/1"))
        .respond_with(json_body(&episodes.to_string(), 200))
        .mount(server)
        .await;
}

/// TMDB with Test Show (1001) and Flat Show (1002) as TV shows.
async fn tmdb_tv(server: &MockServer) {
    mount_show(
        server,
        1001,
        "Test Show",
        2001,
        &[
            (0, vec![tv_episode(9001, 1, "Special", "2019-12-24")]),
            (
                1,
                vec![
                    tv_episode(101, 1, "Pilot", "2020-01-01"),
                    tv_episode(102, 2, "Second", "2020-01-08"),
                    tv_episode(103, 3, "Third", "2020-01-15"),
                ],
            ),
            (2, vec![tv_episode(201, 1, "Return", "2021-06-01")]),
        ],
    )
    .await;
    mount_show(
        server,
        1002,
        "Flat Show",
        2002,
        &[(1, vec![tv_episode(211, 1, "Pilot", "2020-02-01")])],
    )
    .await;
    tv_search(
        server,
        "Test Show",
        vec![tv_result(1001, "Test Show", "2020-01-01")],
    )
    .await;
    tv_search(
        server,
        "Flat Show",
        vec![tv_result(1002, "Flat Show", "2020-01-01")],
    )
    .await;
}

/// A tree named with Sonarr's default templates: the show folder is the
/// series title alone, seasons sit in `Season N` folders and files carry
/// the standard episode name with `{Quality Full}`.
fn show_tree(root: &Path) {
    let pilot = "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv";
    write(root, pilot, 3000);
    write(
        root,
        "Test Show/Season 1/Test Show - S01E02 - Second WEBDL-1080p.mkv",
        2000,
    );
    write(
        root,
        "Test Show/Season 1/Test Show - S01E01-E02 - Both WEBDL-720p.mkv",
        1500,
    );
    write(
        root,
        "Test Show/Season 2/Test Show - S02E01 - Return WEBDL-720p.mkv",
        1800,
    );
    write(
        root,
        "Test Show/Specials/Test Show - S00E01 - Special WEBDL-1080p.mkv",
        900,
    );
    // No episode matches either of these two files.
    write(root, "Test Show/Season 1/random extras.mkv", 100);
    write(
        root,
        "Test Show/Season 1/Test Show - S01E09 - Ghost WEBDL-1080p.mkv",
        100,
    );
    write(root, "Test Show/poster.jpg", 50);
    // A show whose files sit in the show folder, without season folders.
    write(
        root,
        "Flat Show/Flat Show - S01E01 - Pilot WEBDL-1080p.mkv",
        500,
    );
    write(root, "Empty Show (2000)/readme.txt", 5);
}

async fn scan_shows(lib: &Library) -> Value {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/scan"),
            Some(json!({ "rootFolderId": lib.show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

fn show_folder<'a>(scan: &'a Value, name: &str) -> &'a Value {
    scan["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["folderName"] == name)
        .unwrap_or_else(|| panic!("{name} is not listed in {scan}"))
}

fn file_episodes(file: &Value) -> Vec<(i64, i64)> {
    file["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["seasonNumber"].as_i64().unwrap(),
                e["episodeNumber"].as_i64().unwrap(),
            )
        })
        .collect()
}

fn scanned_file<'a>(folder: &'a Value, relative: &str) -> &'a Value {
    folder["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["relativePath"] == relative)
        .unwrap_or_else(|| panic!("{relative} is not listed in {folder}"))
}

fn show_adopt_body(lib: &Library, shows: Value, monitor_option: &str) -> Value {
    json!({
        "rootFolderId": lib.show_root,
        "qualityProfileIds": [lib.show_profile],
        "monitorOption": monitor_option,
        "shows": shows,
    })
}

async fn create_show_profile(lib: &Library, name: &str) -> i64 {
    let (status, profile) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": name,
                "mediaKind": "show",
                "cutoff": 7,
                "items": [{ "type": "quality", "qualityId": 7, "allowed": true }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    profile["id"].as_i64().unwrap()
}

async fn show_profile_links(lib: &Library, show_id: i32) -> Vec<(i64, bool)> {
    let (status, show) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{show}");
    show["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|profile| {
            (
                profile["qualityProfileId"].as_i64().unwrap(),
                profile["isPrimary"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_sonarr_tree_scan_matches_shows_and_maps_files_to_episodes() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());

    let reply = scan_shows(&lib).await;
    assert_eq!(reply["folders"].as_array().unwrap().len(), 3);

    let test = show_folder(&reply, "Test Show");
    assert_eq!(test["status"], "matched");
    assert_eq!(test["tmdbId"], 1001);
    assert_eq!(test["tvdbId"], 2001);
    assert_eq!(test["matchTitle"], "Test Show");
    assert_eq!(test["seasonFolder"], true);
    let pilot = scanned_file(test, "Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv");
    assert_eq!(file_episodes(pilot), [(1, 1)]);
    let both = scanned_file(
        test,
        "Season 1/Test Show - S01E01-E02 - Both WEBDL-720p.mkv",
    );
    assert_eq!(file_episodes(both), [(1, 1), (1, 2)]);
    let special = scanned_file(
        test,
        "Specials/Test Show - S00E01 - Special WEBDL-1080p.mkv",
    );
    assert_eq!(file_episodes(special), [(0, 1)]);
    // Files without a matching episode are listed with none.
    let random = scanned_file(test, "Season 1/random extras.mkv");
    assert_eq!(file_episodes(random), Vec::<(i64, i64)>::new());
    let ghost = scanned_file(test, "Season 1/Test Show - S01E09 - Ghost WEBDL-1080p.mkv");
    assert_eq!(file_episodes(ghost), Vec::<(i64, i64)>::new());

    let flat = show_folder(&reply, "Flat Show");
    assert_eq!(flat["status"], "matched");
    assert_eq!(flat["seasonFolder"], false);
    assert_eq!(
        file_episodes(scanned_file(
            flat,
            "Flat Show - S01E01 - Pilot WEBDL-1080p.mkv"
        )),
        [(1, 1)]
    );
    assert_eq!(
        show_folder(&reply, "Empty Show (2000)")["status"],
        "noVideo"
    );
}

#[tokio::test]
async fn a_show_scan_removes_a_stale_temporary_file() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    let stale = "Test Show/Season 1/.Test Show - S01E04 - Stale WEBDL-1080p.mkv.unseenarr.tmp";
    write(lib.show_dir.path(), stale, 100);

    let reply = scan_shows(&lib).await;

    let test = show_folder(&reply, "Test Show");
    assert!(
        test["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| !file["relativePath"].as_str().unwrap().ends_with(".tmp"))
    );
    assert!(!lib.show_dir.path().join(stale).exists());
}

#[tokio::test]
async fn adopting_a_sonarr_tree_stays_byte_identical_and_stores_the_episodes() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    let before = snapshot(lib.show_dir.path());
    let (status, profile) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Adopted Show Profile",
                "mediaKind": "show",
                "cutoff": 7,
                "items": [{ "type": "quality", "qualityId": 7, "allowed": true }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let chosen_profile = profile["id"].as_i64().unwrap();
    let mut body = show_adopt_body(
        &lib,
        json!([
            { "folderName": "Test Show", "tmdbId": 1001 },
            { "folderName": "Flat Show", "tmdbId": 1002 },
        ]),
        "all",
    );
    body["qualityProfileIds"] = json!([chosen_profile]);

    let (status, adopted) = lib
        .app
        .owner(Method::POST, &format!("{LIBRARY}/shows/adopt"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    let adopted = adopted["adopted"].as_array().unwrap();
    assert_eq!(adopted.len(), 2);
    assert_eq!(adopted[0]["fileCount"], 5);
    assert_eq!(adopted[0]["unmatchedFileCount"], 2);
    assert_eq!(adopted[1]["fileCount"], 1);

    assert_eq!(snapshot(lib.show_dir.path()), before);

    let show_id = adopted[0]["showId"].as_i64().unwrap() as i32;
    let stored = db::shows::find(&lib.app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.folder_name, "Test Show");
    assert!(stored.season_folder);
    let files = db::shows::files_of(&lib.app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(files.len(), 5);
    let primary = db::shows::primary_profile(&lib.app.state.db, show_id)
        .await
        .unwrap()
        .expect("primary show profile");
    assert_eq!(
        i64::from(primary.quality_profile_id),
        chosen_profile,
        "the requested profile is the primary one"
    );
    let pilot = files
        .iter()
        .find(|f| f.relative_path == "Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv")
        .unwrap();
    // WEBDL-1080p is quality 3; the multi-episode file links both episodes.
    assert_eq!(pilot.quality_id, 3);
    let second = files
        .iter()
        .find(|f| f.relative_path == "Season 1/Test Show - S01E02 - Second WEBDL-1080p.mkv")
        .unwrap();
    let both = files
        .iter()
        .find(|f| f.relative_path == "Season 1/Test Show - S01E01-E02 - Both WEBDL-720p.mkv")
        .unwrap();
    let special = files
        .iter()
        .find(|f| f.relative_path == "Specials/Test Show - S00E01 - Special WEBDL-1080p.mkv")
        .unwrap();
    assert_eq!(pilot.show_profile_id, Some(primary.id));
    assert_eq!(second.show_profile_id, Some(primary.id));
    assert_eq!(special.show_profile_id, Some(primary.id));
    assert_eq!(
        both.show_profile_id, None,
        "the smaller multi-episode file stays unmanaged"
    );
    let covered = db::shows::episodes_of_file(&lib.app.state.db, both.id)
        .await
        .unwrap();
    assert_eq!(
        covered
            .iter()
            .map(|e| (e.season_number, e.episode_number))
            .collect::<Vec<_>>(),
        [(1, 1), (1, 2)]
    );
    let flat_id = adopted[1]["showId"].as_i64().unwrap() as i32;
    let flat = db::shows::find(&lib.app.state.db, flat_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!flat.season_folder);
    let flat_primary = db::shows::primary_profile(&lib.app.state.db, flat_id)
        .await
        .unwrap()
        .expect("primary show profile");
    let flat_files = db::shows::files_of(&lib.app.state.db, flat_id)
        .await
        .unwrap();
    assert_eq!(flat_files.len(), 1);
    assert_eq!(flat_files[0].show_profile_id, Some(flat_primary.id));
    for show_id in [show_id, flat_id] {
        let (status, show) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{show}");
        let profiles = show["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["qualityProfileId"], json!(chosen_profile));
        assert_eq!(profiles[0]["isPrimary"], json!(true));
    }

    // A second scan lists only the folder that was never adopted.
    let again = scan_shows(&lib).await;
    let left: Vec<_> = again["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["folderName"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["Empty Show (2000)"]);
}

#[tokio::test]
async fn adopting_an_anime_show_gets_the_proposed_type() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    mount_anime_show(&server).await;
    let lib = library(&server).await;
    write(
        lib.show_dir.path(),
        "Anime Show/Season 1/Anime Show - S01E01 - Pilot WEBDL-1080p.mkv",
        1000,
    );

    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([{ "folderName": "Anime Show", "tmdbId": 1003 }]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    let show_id = adopted["adopted"][0]["showId"].as_i64().unwrap() as i32;
    let stored = db::shows::find(&lib.app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.series_type, "anime");
}

#[tokio::test]
async fn adopting_a_show_folder_ignores_case_when_another_show_uses_it() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    let existing = shows::ActiveModel {
        tvdb_id: Set(Some(9999)),
        tmdb_id: Set(Some(9999)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Legacy Show".into()),
        sort_title: Set("legacy show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("test show".into()),
        root_folder_id: Set(lib.show_root as i32),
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
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["adopted"].as_array().unwrap().is_empty());
    let failed = reply["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["folderName"], "Test Show");
    assert_eq!(failed[0]["code"], "folder_taken");
    assert_eq!(
        failed[0]["message"],
        "Another show or movie in this root folder has the same or a nested folder name"
    );
    let stored = db::shows::list(&lib.app.state.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, existing.id);
}

#[tokio::test]
async fn adopting_shows_without_quality_profiles_uses_the_default_show_profile() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());

    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(json!({
                "rootFolderId": lib.show_root,
                "shows": [{ "folderName": "Test Show", "tmdbId": 1001 }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    let show_id = adopted["adopted"][0]["showId"].as_i64().unwrap() as i32;
    assert_eq!(
        show_profile_links(&lib, show_id).await,
        [(lib.show_profile, true)]
    );
}

#[tokio::test]
async fn adopting_shows_attaches_several_show_profiles_with_the_first_primary() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    let chosen = create_show_profile(&lib, "Chosen Show Profile").await;

    let mut body = show_adopt_body(
        &lib,
        json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
        "all",
    );
    body["qualityProfileIds"] = json!([chosen, lib.show_profile]);
    let (status, adopted) = lib
        .app
        .owner(Method::POST, &format!("{LIBRARY}/shows/adopt"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let show_id = adopted["adopted"][0]["showId"].as_i64().unwrap() as i32;
    let links = show_profile_links(&lib, show_id).await;
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], (chosen, true));
    assert!(links.contains(&(lib.show_profile, false)));
}

#[tokio::test]
async fn adopting_shows_deduplicates_quality_profile_ids() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    let chosen = create_show_profile(&lib, "Duplicate Show Profile").await;

    let mut body = show_adopt_body(
        &lib,
        json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
        "all",
    );
    body["qualityProfileIds"] = json!([chosen, chosen]);
    let (status, adopted) = lib
        .app
        .owner(Method::POST, &format!("{LIBRARY}/shows/adopt"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let show_id = adopted["adopted"][0]["showId"].as_i64().unwrap() as i32;
    assert_eq!(show_profile_links(&lib, show_id).await, [(chosen, true)]);
}

#[tokio::test]
async fn adopting_shows_rejects_bad_quality_profiles() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    for (field, body) in [
        (
            "qualityProfileIds",
            json!({ "rootFolderId": lib.show_root, "qualityProfileIds": [], "shows": [] }),
        ),
        (
            "qualityProfileIds",
            json!({ "rootFolderId": lib.show_root, "qualityProfileIds": [lib.hd], "shows": [] }),
        ),
        (
            "qualityProfileIds",
            json!({ "rootFolderId": lib.show_root,
                    "qualityProfileIds": [lib.show_profile, lib.hd], "shows": [] }),
        ),
        (
            "qualityProfileIds",
            json!({ "rootFolderId": lib.show_root, "qualityProfileIds": [9999], "shows": [] }),
        ),
    ] {
        let (status, reply) = lib
            .app
            .owner(Method::POST, &format!("{LIBRARY}/shows/adopt"), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
    let shows = db::shows::list(&lib.app.state.db).await.unwrap();
    assert!(shows.is_empty());
}

#[tokio::test]
async fn adopting_shows_rejects_bad_monitor_option_and_root_folder() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    for (field, body) in [
        (
            "monitorOption",
            json!({ "rootFolderId": lib.show_root, "qualityProfileIds": [lib.show_profile],
                    "monitorOption": "never", "shows": [] }),
        ),
        (
            "rootFolderId",
            json!({ "rootFolderId": 999, "qualityProfileIds": [lib.show_profile], "shows": [] }),
        ),
    ] {
        let (status, reply) = lib
            .app
            .owner(Method::POST, &format!("{LIBRARY}/shows/adopt"), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
    let shows = db::shows::list(&lib.app.state.db).await.unwrap();
    assert!(shows.is_empty());
}

#[tokio::test]
async fn a_season_folder_leading_episode_is_scanned_and_adopted() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/03 - Title.mkv",
        700,
    );
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/02 - Test Show 1080p.mkv",
        600,
    );
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/00 - Title.mkv",
        500,
    );

    let reply = scan_shows(&lib).await;
    let test = show_folder(&reply, "Test Show");
    assert_eq!(
        file_episodes(scanned_file(test, "Season 1/03 - Title.mkv")),
        [(1, 3)]
    );
    assert!(file_episodes(scanned_file(test, "Season 1/02 - Test Show 1080p.mkv")).is_empty());
    assert!(file_episodes(scanned_file(test, "Season 1/00 - Title.mkv")).is_empty());

    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    let adopted = adopted["adopted"].as_array().unwrap();
    assert_eq!(adopted[0]["fileCount"], 6);
    assert_eq!(adopted[0]["unmatchedFileCount"], 4);
    let show_id = adopted[0]["showId"].as_i64().unwrap() as i32;
    let files = db::shows::files_of(&lib.app.state.db, show_id)
        .await
        .unwrap();
    let title = files
        .iter()
        .find(|file| file.relative_path == "Season 1/03 - Title.mkv")
        .expect("the leading episode file is adopted");
    // The title states no quality, so the extension fallback applies as it
    // does for any other .mkv file.
    assert_eq!(title.quality_id, 4);
    let linked = db::shows::episodes_of_file(&lib.app.state.db, title.id)
        .await
        .unwrap();
    assert_eq!(
        linked
            .iter()
            .map(|episode| (episode.season_number, episode.episode_number))
            .collect::<Vec<_>>(),
        [(1, 3)]
    );
    assert!(
        files
            .iter()
            .all(|file| !file.relative_path.contains("02 - Test Show")
                && !file.relative_path.contains("00 - Title"))
    );
}

#[tokio::test]
async fn a_leading_episode_adopted_file_keeps_the_quality_in_its_name() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/03 - Title 1080p WEB-DL.mkv",
        700,
    );

    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["failed"], json!([]));
    let adopted = adopted["adopted"].as_array().unwrap();
    assert_eq!(adopted[0]["fileCount"], 1);
    assert_eq!(adopted[0]["unmatchedFileCount"], 0);
    let show_id = adopted[0]["showId"].as_i64().unwrap() as i32;
    let files = db::shows::files_of(&lib.app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].relative_path,
        "Season 1/03 - Title 1080p WEB-DL.mkv"
    );
    // WEBDL-1080p is quality 3.
    assert_eq!(files[0].quality_id, 3);
    assert_eq!(files[0].release_group, None);
    assert!(files[0].languages.is_none());
    let linked = db::shows::episodes_of_file(&lib.app.state.db, files[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked
            .iter()
            .map(|episode| (episode.season_number, episode.episode_number))
            .collect::<Vec<_>>(),
        [(1, 3)]
    );
}

#[tokio::test]
async fn adopting_with_missing_skips_the_episodes_that_have_a_file() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());

    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([{ "folderName": "Test Show", "tmdbId": 1001 }]),
                "missing",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let show_id = adopted["adopted"][0]["showId"].as_i64().unwrap() as i32;
    let episodes = db::shows::episodes_of(&lib.app.state.db, show_id)
        .await
        .unwrap();
    let monitored = |season: i32, episode: i32| {
        episodes
            .iter()
            .find(|e| e.season_number == season && e.episode_number == episode)
            .unwrap()
            .monitored
    };
    assert!(!monitored(1, 1));
    assert!(!monitored(1, 2));
    assert!(!monitored(2, 1));
    // S01E03 has no file, so `missing` keeps it monitored.
    assert!(monitored(1, 3));
}

#[tokio::test]
async fn adopt_shows_reports_each_folder_it_cannot_adopt_and_adopts_the_rest() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    Mock::given(method("GET"))
        .and(path("/3/tv/999999"))
        .respond_with(json_body(
            r#"{"status_code":34,"status_message":"not found"}"#,
            404,
        ))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    show_tree(lib.show_dir.path());

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([
                    { "folderName": "Test Show", "tmdbId": 1001 },
                    { "folderName": "../escape", "tmdbId": 1001 },
                    { "folderName": "Nowhere", "tmdbId": 1001 },
                    { "folderName": "Empty Show (2000)", "tmdbId": 1001 },
                    { "folderName": "Flat Show", "tmdbId": 999999 },
                ]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["adopted"].as_array().unwrap().len(), 1);
    let codes: Vec<_> = reply["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["folderName"].as_str().unwrap(),
                f["code"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            ("../escape", "folder_not_found"),
            ("Nowhere", "folder_not_found"),
            ("Empty Show (2000)", "no_video_file"),
            ("Flat Show", "provider_not_found"),
        ]
    );
    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let added = events
        .iter()
        .find(|event| event.kind == "show.added")
        .expect("show.added event from adopt");
    assert_eq!(added.payload["title"], "Test Show");
    assert_eq!(added.payload["rootFolderId"], json!(lib.show_root));
    assert_eq!(added.payload["libraryId"], json!(library_id));
    assert_eq!(
        added.dedupe_key,
        Some(format!("show:{}", added.payload["showId"]))
    );
}

#[tokio::test]
async fn show_scan_without_a_provider_key_is_a_409() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let (_, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": dir.path().to_str().unwrap(),
                "mediaKind": "show"
            })),
        )
        .await;
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/scan"),
            Some(json!({ "rootFolderId": root["id"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["code"], "provider_not_configured");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_show_folder_is_neither_scanned_nor_adopted() {
    use std::os::unix::fs::symlink;

    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    let root = lib.show_dir.path();

    // Outside the root: a real show folder a symlink in the root points
    // at. It must not enter the scan, however good its files look.
    let outside = tempfile::tempdir().unwrap();
    write(
        outside.path(),
        "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv",
        3000,
    );
    symlink(outside.path().join("Test Show"), root.join("Test Show")).unwrap();

    // A real folder with one real file and one file that is a symlink to
    // a file outside it: only the real file may be listed or stored.
    let linked_file = outside.path().join("elsewhere.mkv");
    fs::write(&linked_file, vec![b'y'; 900]).unwrap();
    write(
        root,
        "Flat Show/Flat Show - S01E01 - Pilot WEBDL-1080p.mkv",
        500,
    );
    symlink(
        &linked_file,
        root.join("Flat Show/Flat Show - S01E01 - Linked WEBDL-1080p.mkv"),
    )
    .unwrap();

    let reply = scan_shows(&lib).await;
    let names: Vec<_> = reply["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["folderName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Flat Show"]);
    let flat = show_folder(&reply, "Flat Show");
    let files: Vec<_> = flat["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["relativePath"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["Flat Show - S01E01 - Pilot WEBDL-1080p.mkv"]);

    // Adopt re-checks the disk itself: the symlink and a path that climbs
    // out of the root are refused, the real folder is adopted.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                &lib,
                json!([
                    { "folderName": "Test Show", "tmdbId": 1001 },
                    { "folderName": "../outside", "tmdbId": 1001 },
                    { "folderName": "Flat Show", "tmdbId": 1002 },
                ]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["adopted"].as_array().unwrap().len(), 1);
    assert_eq!(reply["adopted"][0]["folderName"], "Flat Show");
    assert_eq!(reply["adopted"][0]["fileCount"], 1);
    assert_eq!(reply["adopted"][0]["unmatchedFileCount"], 0);
    let codes: Vec<_> = reply["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["folderName"].as_str().unwrap(),
                f["code"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            ("../outside", "folder_not_found"),
            ("Test Show", "folder_not_found"),
        ]
    );
    let shows = db::shows::list(&lib.app.state.db).await.unwrap();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].folder_name, "Flat Show");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_movie_folder_is_neither_scanned_nor_adopted() {
    use std::os::unix::fs::symlink;

    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    let root = lib.dir.path();

    let outside = tempfile::tempdir().unwrap();
    write(
        outside.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        3000,
    );
    symlink(
        outside.path().join("The Matrix (1999)"),
        root.join("The Matrix (1999)"),
    )
    .unwrap();
    write(root, "Dune (2021)/Dune (2021) WEBDL-1080p.mkv", 2000);

    let reply = scan(&lib).await;
    let names: Vec<_> = reply["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["folderName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Dune (2021)"]);

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                &lib,
                json!([
                    { "folderName": "The Matrix (1999)", "tmdbId": 603 },
                    { "folderName": "../outside", "tmdbId": 603 },
                    { "folderName": "Dune (2021)", "tmdbId": 438631 },
                ]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["adopted"].as_array().unwrap().len(), 1);
    assert_eq!(reply["adopted"][0]["folderName"], "Dune (2021)");
    let codes: Vec<_> = reply["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["folderName"].as_str().unwrap(),
                f["code"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            ("../outside", "folder_not_found"),
            ("The Matrix (1999)", "folder_not_found"),
        ]
    );
    let ids = db::movies::tmdb_ids(&lib.app.state.db).await.unwrap();
    assert_eq!(ids, [438631]);
}

async fn create_library(app: &App, name: &str) -> i32 {
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": name })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
}

async fn create_root(app: &App, dir: &Path, library_id: Option<i32>, media_kind: &str) -> i64 {
    let mut body = json!({
        "path": dir.to_string_lossy(),
        "mediaKind": media_kind,
    });
    if let Some(library_id) = library_id {
        body["libraryId"] = json!(library_id);
    }
    let (status, reply) = app
        .owner(Method::POST, "/api/v1/root-folders", Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

async fn adopt(lib: &Library, folder: &str, tmdb_id: i64) -> i64 {
    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/adopt"),
            Some(adopt_body(
                lib,
                json!([{ "folderName": folder, "tmdbId": tmdb_id }]),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    adopted["adopted"][0]["movieId"].as_i64().unwrap()
}

async fn adopt_show(lib: &Library, folder: &str, tmdb_id: i64) -> i64 {
    let (status, adopted) = lib
        .app
        .owner(
            Method::POST,
            &format!("{LIBRARY}/shows/adopt"),
            Some(show_adopt_body(
                lib,
                json!([{ "folderName": folder, "tmdbId": tmdb_id }]),
                "all",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    adopted["adopted"][0]["showId"].as_i64().unwrap()
}

fn change_paths(reply: &Value) -> Vec<(&str, &str, &str)> {
    reply["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            (
                change["kind"].as_str().unwrap(),
                change["oldPath"].as_str().unwrap(),
                change["newPath"].as_str().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn movie_rename_previews_then_applies_folder_file_subtitle_and_side_file() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/Old.Movie.Bluray-1080p.mkv",
        3000,
    );
    write(
        lib.dir.path(),
        "The Matrix (1999)/Old.Movie.Bluray-1080p.en.srt",
        12,
    );
    write(
        lib.dir.path(),
        "The Matrix (1999)/Old.Movie.Bluray-1080p.nfo",
        7,
    );
    let movie_id = adopt(&lib, "The Matrix (1999)", 603).await;

    // Changing the template does not rename existing files.
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({
                "movieFolder": "{Movie Title} ({Release Year}) [Renamed]",
                "movieFile": "{Movie Title} ({Release Year}) {Quality Full}",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let old_folder = lib.dir.path().join("The Matrix (1999)");
    let new_folder = lib.dir.path().join("The Matrix (1999) [Renamed]");
    assert!(old_folder.join("Old.Movie.Bluray-1080p.mkv").exists());
    assert!(!new_folder.exists());
    assert_eq!(
        movie_files(&lib, movie_id).await[0]["relativePath"],
        "Old.Movie.Bluray-1080p.mkv"
    );

    let (status, preview) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/rename"),
            Some(json!({ "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["dryRun"], true);
    let paths = change_paths(&preview);
    assert!(
        paths.contains(&(
            "folder",
            old_folder.to_str().unwrap(),
            new_folder.to_str().unwrap()
        )),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "video"
            && *old
                == old_folder
                    .join("Old.Movie.Bluray-1080p.mkv")
                    .to_str()
                    .unwrap()
            && *new
                == new_folder
                    .join("The Matrix (1999) Bluray-1080p.mkv")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "subtitle"
            && *old
                == old_folder
                    .join("Old.Movie.Bluray-1080p.en.srt")
                    .to_str()
                    .unwrap()
            && *new
                == new_folder
                    .join("The Matrix (1999) Bluray-1080p.en.srt")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "sidecar"
            && *old
                == old_folder
                    .join("Old.Movie.Bluray-1080p.nfo")
                    .to_str()
                    .unwrap()
            && *new
                == new_folder
                    .join("The Matrix (1999) Bluray-1080p.nfo")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    // A preview writes nothing.
    assert!(old_folder.exists());
    assert!(!new_folder.exists());

    let (status, applied) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/rename"),
            Some(json!({ "dryRun": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["dryRun"], false);
    assert_eq!(change_paths(&applied), paths);
    assert!(!old_folder.exists());
    assert_eq!(
        fs::read(new_folder.join("The Matrix (1999) Bluray-1080p.mkv"))
            .unwrap()
            .len(),
        3000
    );
    assert_eq!(
        fs::read(new_folder.join("The Matrix (1999) Bluray-1080p.en.srt"))
            .unwrap()
            .len(),
        12
    );
    assert_eq!(
        fs::read(new_folder.join("The Matrix (1999) Bluray-1080p.nfo"))
            .unwrap()
            .len(),
        7
    );
    assert!(!new_folder.join("Old.Movie.Bluray-1080p.mkv").exists());

    let (_, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(movie["folderName"], "The Matrix (1999) [Renamed]");
    assert_eq!(
        movie_files(&lib, movie_id).await[0]["relativePath"],
        "The Matrix (1999) Bluray-1080p.mkv"
    );
    let (_, subtitles) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/subtitles"),
            None,
        )
        .await;
    assert_eq!(
        subtitles["subtitles"][0]["relativePath"],
        "The Matrix (1999) Bluray-1080p.en.srt"
    );
}

#[tokio::test]
async fn rename_refuses_to_overwrite_an_existing_file() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/Old.Movie.Bluray-1080p.mkv",
        3000,
    );
    let movie_id = adopt(&lib, "The Matrix (1999)", 603).await;
    let folder = lib.dir.path().join("The Matrix (1999)");
    let target = folder.join("The Matrix (1999) Bluray-1080p.mkv");
    fs::write(&target, b"keep me").unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/rename"),
            Some(json!({ "dryRun": false })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "path_exists", "{reply}");
    assert_eq!(fs::read(&target).unwrap(), b"keep me");
    assert!(folder.join("Old.Movie.Bluray-1080p.mkv").exists());
    assert_eq!(
        movie_files(&lib, movie_id).await[0]["relativePath"],
        "Old.Movie.Bluray-1080p.mkv"
    );
}

#[tokio::test]
async fn move_previews_applies_and_keeps_a_hardlinked_download() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        3000,
    );
    let movie_id = adopt(&lib, "The Matrix (1999)", 603).await;
    let download = tempfile::tempdir().unwrap();
    let download_file = download.path().join("The.Matrix.mkv");
    fs::hard_link(
        lib.dir
            .path()
            .join("The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv"),
        &download_file,
    )
    .unwrap();
    let target = tempfile::tempdir().unwrap();
    let target_root = create_root(&lib.app, target.path(), None, "movie").await;

    let (status, preview) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(json!({ "rootFolderId": target_root, "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let old_folder = lib.dir.path().join("The Matrix (1999)");
    let new_folder = target.path().join("The Matrix (1999)");
    let paths = change_paths(&preview);
    assert!(
        paths.contains(&(
            "folder",
            old_folder.to_str().unwrap(),
            new_folder.to_str().unwrap()
        )),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "video"
            && *old
                == old_folder
                    .join("The Matrix (1999) Bluray-1080p.mkv")
                    .to_str()
                    .unwrap()
            && *new
                == new_folder
                    .join("The Matrix (1999) Bluray-1080p.mkv")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(old_folder.exists());
    assert!(!new_folder.exists());

    let (status, applied) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(json!({ "rootFolderId": target_root, "dryRun": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert!(!old_folder.exists());
    assert_eq!(
        fs::read(new_folder.join("The Matrix (1999) Bluray-1080p.mkv"))
            .unwrap()
            .len(),
        3000
    );
    assert_eq!(
        fs::read(&download_file).unwrap().len(),
        3000,
        "the download hardlink keeps seeding"
    );
    let (_, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(movie["rootFolderId"], target_root);
}

#[tokio::test]
async fn move_refuses_an_existing_folder_and_a_root_of_the_other_kind() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        3000,
    );
    let movie_id = adopt(&lib, "The Matrix (1999)", 603).await;
    let target = tempfile::tempdir().unwrap();
    let target_root = create_root(&lib.app, target.path(), None, "movie").await;
    fs::create_dir(target.path().join("The Matrix (1999)")).unwrap();
    fs::write(target.path().join("The Matrix (1999)/keep.txt"), b"keep").unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(json!({ "rootFolderId": target_root })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "path_exists", "{reply}");
    assert!(lib.dir.path().join("The Matrix (1999)").exists());
    assert_eq!(
        fs::read(target.path().join("The Matrix (1999)/keep.txt")).unwrap(),
        b"keep"
    );

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(json!({ "rootFolderId": lib.show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "rootFolderId");
}

#[tokio::test]
async fn moving_a_movie_needs_library_edit_in_source_and_target_libraries() {
    let server = MockServer::start().await;
    tmdb(&server).await;
    let lib = library(&server).await;
    write(
        lib.dir.path(),
        "The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
        3000,
    );
    let movie_id = adopt(&lib, "The Matrix (1999)", 603).await;
    let default_library = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let kids_library = create_library(&lib.app, "Kids").await;
    let kids_dir = tempfile::tempdir().unwrap();
    let kids_root = create_root(&lib.app, kids_dir.path(), Some(kids_library), "movie").await;

    let (_, editor, _) = lib
        .app
        .member_in_libraries(
            "editor@example.com",
            &["library:read", "library:edit"],
            &[default_library],
        )
        .await;
    // Source library only: the target library is outside scope.
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(&editor),
            Some(json!({ "rootFolderId": kids_root, "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    // Reading the move targets shows only the source library.
    let (status, _, targets) = lib
        .app
        .send(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=movie",
            Some(&editor),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{targets}");
    let ids: Vec<i64> = targets
        .as_array()
        .unwrap()
        .iter()
        .map(|folder| folder["id"].as_i64().unwrap())
        .collect();
    assert!(ids.contains(&lib.root), "{targets}");
    assert!(!ids.contains(&kids_root), "{targets}");

    // Target library only: the source library is outside scope.
    let (_, only_kids, _) = lib
        .app
        .member_in_libraries(
            "kids@example.com",
            &["library:read", "library:edit"],
            &[kids_library],
        )
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(&only_kids),
            Some(json!({ "rootFolderId": kids_root, "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    // Without library:edit the route refuses.
    let (_, reader, _) = lib
        .app
        .member_in_libraries(
            "reader@example.com",
            &["library:read"],
            &[default_library, kids_library],
        )
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(&reader),
            Some(json!({ "rootFolderId": kids_root, "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "library:edit");
    let (status, _, reply) = lib
        .app
        .send(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=movie",
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");

    // With both libraries the move succeeds.
    let (_, both, _) = lib
        .app
        .member_in_libraries(
            "both@example.com",
            &["library:read", "library:edit"],
            &[default_library, kids_library],
        )
        .await;
    let (status, _, applied) = lib
        .app
        .send(
            Method::POST,
            &format!("/api/v1/movies/{movie_id}/move"),
            Some(&both),
            Some(json!({ "rootFolderId": kids_root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert!(kids_dir.path().join("The Matrix (1999)").exists());
    let (status, _, targets) = lib
        .app
        .send(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=movie",
            Some(&both),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{targets}");
    let ids: Vec<i64> = targets
        .as_array()
        .unwrap()
        .iter()
        .map(|folder| folder["id"].as_i64().unwrap())
        .collect();
    assert!(
        ids.contains(&lib.root) && ids.contains(&kids_root),
        "{targets}"
    );
}

#[tokio::test]
async fn show_rename_previews_and_applies_folder_season_and_episode_names() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv",
        3000,
    );
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.en.srt",
        12,
    );
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.nfo",
        5,
    );
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/Test Show - S01E02 - Second WEBDL-1080p.mkv",
        2000,
    );
    let show_id = adopt_show(&lib, "Test Show", 1001).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/naming",
            Some(json!({
                "showFolder": "{Series Title} ({Series Year})",
                "seasonFolder": "Season {season:00}",
                "episodeStandard": "{Series Title} - S{season:00}E{episode:00} - {Episode Title} [{Quality Full}]",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let old_folder = lib.show_dir.path().join("Test Show");
    let new_folder = lib.show_dir.path().join("Test Show (2020)");
    assert!(old_folder.exists());
    assert!(!new_folder.exists());

    let (status, preview) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/rename"),
            Some(json!({ "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let paths = change_paths(&preview);
    assert!(
        paths.contains(&(
            "folder",
            old_folder.to_str().unwrap(),
            new_folder.to_str().unwrap()
        )),
        "{preview}"
    );
    let new_video = new_folder.join("Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].mkv");
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "video"
            && *old
                == old_folder
                    .join("Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv")
                    .to_str()
                    .unwrap()
            && *new == new_video.to_str().unwrap()),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, _, new)| *kind == "subtitle"
            && *new
                == new_folder
                    .join("Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].en.srt")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, _, new)| *kind == "sidecar"
            && *new
                == new_folder
                    .join("Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].nfo")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(old_folder.exists());
    assert!(!new_folder.exists());

    let (status, applied) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/rename"),
            Some(json!({ "dryRun": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert!(!old_folder.exists());
    assert_eq!(fs::read(&new_video).unwrap().len(), 3000);
    assert_eq!(
        fs::read(new_folder.join("Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].en.srt"))
            .unwrap()
            .len(),
        12
    );
    assert_eq!(
        fs::read(new_folder.join("Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].nfo"))
            .unwrap()
            .len(),
        5
    );
    assert!(
        new_folder
            .join("Season 01/Test Show - S01E02 - Second [WEBDL-1080p].mkv")
            .exists()
    );
    let (_, show) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
        .await;
    assert_eq!(show["folderName"], "Test Show (2020)");
    let stored = db::shows::files_of(&lib.app.state.db, show_id as i32)
        .await
        .unwrap();
    let mut paths: Vec<String> = stored.into_iter().map(|file| file.relative_path).collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].mkv",
            "Season 01/Test Show - S01E02 - Second [WEBDL-1080p].mkv",
        ]
    );
    let (_, subtitles) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/subtitles"),
            None,
        )
        .await;
    assert_eq!(
        subtitles["subtitles"][0]["relativePath"],
        "Season 01/Test Show - S01E01 - Pilot [WEBDL-1080p].en.srt"
    );
}

#[tokio::test]
async fn show_move_previews_applies_and_needs_show_root_and_both_libraries() {
    let server = MockServer::start().await;
    tmdb_tv(&server).await;
    let lib = library(&server).await;
    write(
        lib.show_dir.path(),
        "Test Show/Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv",
        3000,
    );
    let show_id = adopt_show(&lib, "Test Show", 1001).await;
    let target = tempfile::tempdir().unwrap();
    let target_root = create_root(&lib.app, target.path(), None, "show").await;
    let default_library = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let kids_library = create_library(&lib.app, "Kids Shows").await;
    let kids_dir = tempfile::tempdir().unwrap();
    let kids_show_root = create_root(&lib.app, kids_dir.path(), Some(kids_library), "show").await;

    // A movie root folder is refused.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/move"),
            Some(json!({ "rootFolderId": lib.root })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "rootFolderId");

    // The target library needs library:edit.
    let (_, editor, _) = lib
        .app
        .member_in_libraries(
            "show-editor@example.com",
            &["library:read", "library:edit"],
            &[default_library],
        )
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/move"),
            Some(&editor),
            Some(json!({ "rootFolderId": kids_show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    // Preview then apply to the other show root folder.
    let old_folder = lib.show_dir.path().join("Test Show");
    let new_folder = target.path().join("Test Show");
    let (status, preview) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/move"),
            Some(json!({ "rootFolderId": target_root, "dryRun": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let paths = change_paths(&preview);
    assert!(
        paths.contains(&(
            "folder",
            old_folder.to_str().unwrap(),
            new_folder.to_str().unwrap()
        )),
        "{preview}"
    );
    assert!(
        paths.iter().any(|(kind, old, new)| *kind == "video"
            && *old
                == old_folder
                    .join("Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv")
                    .to_str()
                    .unwrap()
            && *new
                == new_folder
                    .join("Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv")
                    .to_str()
                    .unwrap()),
        "{preview}"
    );
    assert!(old_folder.exists());
    assert!(!new_folder.exists());

    let (status, applied) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/move"),
            Some(json!({ "rootFolderId": target_root })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert!(!old_folder.exists());
    assert_eq!(
        fs::read(new_folder.join("Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv"))
            .unwrap()
            .len(),
        3000
    );
    let (_, show) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
        .await;
    assert_eq!(show["rootFolderId"], target_root);
}

#[tokio::test]
async fn move_targets_are_filtered_by_media_kind() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    let extra_movies = tempfile::tempdir().unwrap();
    let extra_movie_root = create_root(&lib.app, extra_movies.path(), None, "movie").await;
    let extra_shows = tempfile::tempdir().unwrap();
    let extra_show_root = create_root(&lib.app, extra_shows.path(), None, "show").await;

    let (status, movie_targets) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=movie",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{movie_targets}");
    let mut ids: Vec<i64> = movie_targets
        .as_array()
        .unwrap()
        .iter()
        .map(|folder| folder["id"].as_i64().unwrap())
        .collect();
    ids.sort();
    let mut expected = vec![lib.root, extra_movie_root];
    expected.sort();
    assert_eq!(ids, expected, "{movie_targets}");

    let (status, show_targets) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=show",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{show_targets}");
    let mut ids: Vec<i64> = show_targets
        .as_array()
        .unwrap()
        .iter()
        .map(|folder| folder["id"].as_i64().unwrap())
        .collect();
    ids.sort();
    let mut expected = vec![lib.show_root, extra_show_root];
    expected.sort();
    assert_eq!(ids, expected, "{show_targets}");

    let (status, reply) = lib
        .app
        .owner(
            Method::GET,
            "/api/v1/root-folders/move-targets?mediaKind=music",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "mediaKind");
}
