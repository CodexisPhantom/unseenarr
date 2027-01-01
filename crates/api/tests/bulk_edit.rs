//! Bulk editing of movies and shows (issue #354) and bulk deleting (#690):
//! the native `POST /movies/bulk-edit`, `POST /shows/bulk-edit`,
//! `POST /movies/bulk-delete` and `POST /shows/bulk-delete` routes, the
//! Radarr `PUT /movie/editor` and Sonarr `PUT /series/editor` +
//! `POST /seasonpass` compat routes. Movies and shows are seeded through the
//! db layer, so no metadata mock is needed.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, Set};
use db::entities::{movie_files, movies, role_permissions, roles, user_role_libraries, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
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

    /// A user holding `permissions` in every library (`library_ids` empty)
    /// or only in `library_ids` when it is not empty.
    async fn member(&self, email: &str, permissions: &[&str], library_ids: &[i32]) -> String {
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
            all_libraries: Set(library_ids.is_empty()),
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
        cookie.unwrap()
    }

    async fn create_key(&self, permissions: &[&str]) -> String {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(json!({ "name": "Bulk", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    async fn compat(
        &self,
        method: Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header("X-Api-Key", key);
        let request = match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

struct Library {
    app: App,
    root: i32,
    root_path: String,
    hd: i32,
    uhd: i32,
    show_any: i32,
    show_hd: i32,
}

async fn library() -> Library {
    let app = App::new().await;
    let root_dir = app._dir.path().join("movies");
    std::fs::create_dir_all(&root_dir).unwrap();
    let root_path = root_dir.to_str().unwrap().to_owned();
    let (status, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": root_path })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let (status, profiles) = app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{profiles}");
    let find = |name: &str, kind: &str| {
        profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name && p["mediaKind"] == kind)
            .unwrap_or_else(|| panic!("seeded {kind} profile {name}"))["id"]
            .as_i64()
            .unwrap() as i32
    };
    let show_hd = db::entities::quality_profiles::ActiveModel {
        name: Set("Bulk HD".into()),
        media_kind: Set("show".into()),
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
    .id;
    Library {
        root: root["id"].as_i64().unwrap() as i32,
        root_path: root_dir.to_str().unwrap().to_owned(),
        hd: find("HD-1080p", "movie"),
        uhd: find("Ultra-HD", "movie"),
        show_any: find("Any", "show"),
        show_hd,
        app,
    }
}

async fn tag(lib: &Library, label: &str) -> i32 {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": label })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap() as i32
}

async fn seed_movie(lib: &Library, root: i32, tmdb_id: i32, title: &str, tags: &[i32]) -> i32 {
    let movie = db::movies::create(
        &lib.app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id,
                imdb_id: Some(format!("tt{tmdb_id}")),
                title: title.into(),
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
            root_folder_id: root,
            folder_name: format!("{title} (2020)"),
            monitored: true,
            minimum_availability: "released".into(),
            collection_id: None,
        },
        &[lib.hd],
        tags,
    )
    .await
    .unwrap();
    movie.model.id
}

fn episode(tmdb_id: i32, number: i32) -> db::shows::EpisodeMetadata {
    db::shows::EpisodeMetadata {
        tmdb_id,
        tvdb_id: None,
        episode_number: number,
        absolute_number: None,
        title: format!("Episode {number}"),
        overview: None,
        air_date: Some("2020-01-01".into()),
        air_date_utc: None,
        runtime: Some(45),
    }
}

async fn seed_show(lib: &Library, tmdb_id: i32, title: &str, seasons: &[i32]) -> i32 {
    seed_show_in(lib, lib.root, tmdb_id, title, seasons).await
}

async fn seed_show_in(
    lib: &Library,
    root_folder_id: i32,
    tmdb_id: i32,
    title: &str,
    seasons: &[i32],
) -> i32 {
    let season_meta: Vec<db::shows::SeasonMetadata> = seasons
        .iter()
        .map(|number| db::shows::SeasonMetadata {
            season_number: *number,
            episodes: vec![episode(tmdb_id * 100 + *number, 1)],
        })
        .collect();
    let show = db::shows::create(
        &lib.app.state.db,
        db::shows::NewShow {
            metadata: db::shows::Metadata {
                tmdb_id,
                tvdb_id: None,
                imdb_id: None,
                title: title.into(),
                original_title: None,
                original_language: None,
                sort_title: title.to_lowercase(),
                year: 2020,
                overview: None,
                runtime: Some(45),
                status: "continuing".into(),
                network: None,
                poster_path: None,
                proposed_series_type: "standard".into(),
                alternative_titles: Vec::new(),
                seasons: season_meta,
            },
            metadata_provider: "tmdb".into(),
            root_folder_id,
            folder_name: format!("{title} (2020)"),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: vec![lib.show_any],
            tag_ids: vec![],
        },
    )
    .await
    .unwrap();
    show.id
}

/// Adds a second library and its root folder under the test directory.
async fn add_library(lib: &Library, name: &str, dir_name: &str) -> (i32, i32) {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": name })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let library_id = reply["id"].as_i64().unwrap() as i32;
    let dir = lib.app._dir.path().join(dir_name);
    std::fs::create_dir_all(&dir).unwrap();
    let (status, root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": dir.to_str().unwrap(),
                "libraryId": library_id,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    (library_id, root["id"].as_i64().unwrap() as i32)
}

#[tokio::test]
async fn bulk_edit_movies_applies_monitored_availability_tags_and_profile() {
    let lib = library().await;
    let kids = tag(&lib, "kids").await;
    let family = tag(&lib, "family").await;
    let first = seed_movie(&lib, lib.root, 101, "Alpha", &[kids]).await;
    let second = seed_movie(&lib, lib.root, 102, "Beta", &[]).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(json!({
                "ids": [first, second, first],
                "monitored": false,
                "minimumAvailability": "announced",
                "addTags": [family],
                "removeTags": [kids],
                "qualityProfileId": lib.uhd,
                "rootFolderId": 9999,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let movies = reply.as_array().unwrap();
    assert_eq!(movies.len(), 2);
    assert_eq!(movies[0]["id"], first);
    assert_eq!(movies[1]["id"], second);
    for movie in movies {
        assert_eq!(movie["monitored"], false);
        assert_eq!(movie["minimumAvailability"], "announced");
        assert_eq!(movie["tags"], json!([family]));
        // The root folder is not changed by a bulk edit.
        assert_eq!(movie["rootFolderId"], lib.root);
        assert_eq!(movie["profiles"].as_array().unwrap().len(), 2);
        assert_eq!(movie["profiles"][0]["qualityProfileId"], lib.uhd);
        assert_eq!(movie["profiles"][0]["isPrimary"], true);
    }

    // `tags` replaces the whole set.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(json!({ "ids": [first], "tags": [kids] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["tags"], json!([kids]));
}

#[tokio::test]
async fn bulk_edit_movies_refuses_the_whole_request_on_bad_input() {
    let lib = library().await;
    let kids = tag(&lib, "kids").await;
    let movie = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;

    for body in [
        json!({ "ids": [], "monitored": false }),
        json!({ "ids": [movie], "minimumAvailability": "bogus" }),
        json!({ "ids": [movie], "tags": [kids], "addTags": [kids] }),
        json!({ "ids": [movie], "addTags": [9999] }),
        json!({ "ids": [movie], "qualityProfileId": 9999 }),
        // A show profile is not a movie profile.
        json!({ "ids": [movie], "qualityProfileId": lib.show_any }),
    ] {
        let (status, reply) = lib
            .app
            .owner(Method::POST, "/api/v1/movies/bulk-edit", Some(body.clone()))
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body} -> {reply}"
        );
    }

    // One missing id refuses everything and changes nothing.
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(json!({ "ids": [movie, 9999], "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);
}

#[tokio::test]
async fn bulk_edit_movies_checks_permissions_and_library_scope() {
    let lib = library().await;
    let restricted = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;

    let reader = lib
        .app
        .member("reader@example.com", &["library:read"], &[])
        .await;
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(&reader),
            Some(json!({ "ids": [restricted], "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A second library with its own root folder and movie.
    let (status, kids_lib) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_lib}");
    let kids_lib_id = kids_lib["id"].as_i64().unwrap() as i32;
    let kids_dir = lib.app._dir.path().join("kids");
    std::fs::create_dir_all(&kids_dir).unwrap();
    let (status, kids_root) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({
                "path": kids_dir.to_str().unwrap(),
                "libraryId": kids_lib_id,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_root}");
    let kids_root_id = kids_root["id"].as_i64().unwrap() as i32;
    let kids_movie = seed_movie(&lib, kids_root_id, 202, "Kids Film", &[]).await;

    // An editor scoped to Kids cannot touch the default library's movie;
    // naming both refuses the whole request.
    let editor = lib
        .app
        .member("editor@example.com", &["library:edit"], &[kids_lib_id])
        .await;
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(&editor),
            Some(json!({ "ids": [kids_movie, restricted], "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{kids_movie}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);

    // Inside the scoped library the edit works, but attaching a new
    // profile needs `library:add` there too.
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(&editor),
            Some(json!({
                "ids": [kids_movie],
                "qualityProfileId": lib.uhd,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-edit",
            Some(&editor),
            Some(json!({ "ids": [kids_movie], "monitored": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["monitored"], false);
}

#[tokio::test]
async fn bulk_edit_shows_applies_fields_and_the_season_pass() {
    let lib = library().await;
    let family = tag(&lib, "family").await;
    let first = seed_show(&lib, 1001, "Alpha Show", &[1, 2]).await;
    let second = seed_show(&lib, 1002, "Beta Show", &[1]).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-edit",
            Some(json!({
                "ids": [first, second],
                "monitorNewItems": "none",
                "seriesType": "daily",
                "addTags": [family],
                "qualityProfileId": lib.show_hd,
                "seasons": [
                    { "seasonNumber": 1, "monitored": false },
                    { "seasonNumber": 2, "monitored": true },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let shows = reply.as_array().unwrap();
    assert_eq!(shows.len(), 2);
    for show in shows {
        assert_eq!(show["monitorNewItems"], "none");
        assert_eq!(show["seriesType"], "daily");
        assert_eq!(show["tags"], json!([family]));
        assert_eq!(show["profiles"][0]["qualityProfileId"], lib.show_hd);
        assert_eq!(show["profiles"][0]["isPrimary"], true);
        let season_one = show["seasons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|season| season["seasonNumber"] == 1)
            .unwrap();
        assert_eq!(season_one["monitored"], false);
        assert_eq!(season_one["episodes"][0]["monitored"], false);
    }
    // Season 2 exists only on the first show and now cascades there.
    let season_two = shows[0]["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 2)
        .unwrap();
    assert_eq!(season_two["monitored"], true);
    assert_eq!(season_two["episodes"][0]["monitored"], true);

    // Bad input and missing ids refuse the whole request.
    for (body, expected) in [
        (
            json!({ "ids": [first], "monitorNewItems": "bogus" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({ "ids": [first], "seriesType": "bogus" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({ "ids": [first, 9999], "monitored": false }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, _) = lib
            .app
            .owner(Method::POST, "/api/v1/shows/bulk-edit", Some(body))
            .await;
        assert_eq!(status, expected);
    }
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);
}

#[tokio::test]
async fn compat_movie_editor_applies_apply_tags_and_sets_the_primary_profile() {
    let lib = library().await;
    let kids = tag(&lib, "kids").await;
    let family = tag(&lib, "family").await;
    let first = seed_movie(&lib, lib.root, 101, "Alpha", &[kids]).await;
    let second = seed_movie(&lib, lib.root, 102, "Beta", &[]).await;
    let key = lib
        .app
        .create_key(&["library:read", "library:edit", "library:add"])
        .await;

    let (status, reply) = lib
        .app
        .compat(
            Method::PUT,
            "/radarr/api/v3/movie/editor",
            &key,
            Some(json!({
                "movieIds": [first, second],
                "monitored": false,
                "minimumAvailability": "announced",
                "qualityProfileId": lib.uhd,
                "rootFolderPath": "/elsewhere",
                "tags": [family],
                "applyTags": "add",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let movies = reply.as_array().unwrap();
    assert_eq!(movies.len(), 2);
    assert_eq!(movies[0]["monitored"], false);
    assert_eq!(movies[0]["minimumAvailability"], "announced");
    assert_eq!(movies[0]["qualityProfileId"], lib.uhd);
    assert_eq!(movies[0]["tags"], json!([kids, family]));
    assert_eq!(movies[1]["tags"], json!([family]));
    // `rootFolderPath` rides along in the editor resource and is ignored.
    assert_eq!(movies[0]["rootFolderPath"], lib.root_path);

    // `applyTags: "remove"` drops a tag from every movie.
    let (status, reply) = lib
        .app
        .compat(
            Method::PUT,
            "/radarr/api/v3/movie/editor",
            &key,
            Some(json!({
                "movieIds": [first, second],
                "tags": [kids],
                "applyTags": "remove",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["tags"], json!([family]));

    // One unknown id refuses the whole editor request.
    let (status, _) = lib
        .app
        .compat(
            Method::PUT,
            "/radarr/api/v3/movie/editor",
            &key,
            Some(json!({ "movieIds": [first, 9999], "monitored": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], false);
}

#[tokio::test]
async fn compat_series_editor_and_seasonpass_apply_bulk_changes() {
    let lib = library().await;
    let family = tag(&lib, "family").await;
    let first = seed_show(&lib, 1001, "Alpha Show", &[1, 2]).await;
    let second = seed_show(&lib, 1002, "Beta Show", &[1]).await;
    let key = lib
        .app
        .create_key(&["library:read", "library:edit", "library:add"])
        .await;

    let (status, reply) = lib
        .app
        .compat(
            Method::PUT,
            "/sonarr/api/v3/series/editor",
            &key,
            Some(json!({
                "seriesIds": [first, second],
                "monitorNewItems": "none",
                "seriesType": "daily",
                "qualityProfileId": lib.show_hd,
                "rootFolderPath": "/elsewhere",
                "tags": [family],
                "applyTags": "replace",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let series = reply.as_array().unwrap();
    assert_eq!(series.len(), 2);
    assert_eq!(series[0]["monitorNewItems"], "none");
    assert_eq!(series[0]["seriesType"], "daily");
    assert_eq!(series[0]["qualityProfileId"], lib.show_hd);
    assert_eq!(series[0]["tags"], json!([family]));
    assert_eq!(series[0]["rootFolderPath"], lib.root_path);

    // The season pass sets one season of one series; `monitoringOptions`
    // rides along and is ignored.
    let (status, reply) = lib
        .app
        .compat(
            Method::POST,
            "/sonarr/api/v3/seasonpass",
            &key,
            Some(json!({
                "series": [{
                    "id": first,
                    "seasons": [{ "seasonNumber": 2, "monitored": false }],
                }],
                "monitoringOptions": { "monitor": "future" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let season = one["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 2)
        .unwrap();
    assert_eq!(season["monitored"], false);
    assert_eq!(season["episodes"][0]["monitored"], false);

    // An unknown season refuses the season pass with a validation error
    // and changes nothing.
    let (status, _) = lib
        .app
        .compat(
            Method::POST,
            "/sonarr/api/v3/seasonpass",
            &key,
            Some(json!({
                "series": [{
                    "id": first,
                    "monitored": false,
                    "seasons": [{ "seasonNumber": 99, "monitored": false }],
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);
}

#[tokio::test]
async fn compat_seasonpass_refuses_the_whole_request_atomically() {
    let lib = library().await;
    let first = seed_show(&lib, 1001, "Alpha Show", &[1, 2]).await;
    let second = seed_show(&lib, 1002, "Beta Show", &[1]).await;
    let key = lib
        .app
        .create_key(&["library:read", "library:edit", "library:add"])
        .await;

    // The valid first entry must not change when a later entry fails:
    // a missing series answers 404 and changes nothing.
    let (status, _) = lib
        .app
        .compat(
            Method::POST,
            "/sonarr/api/v3/seasonpass",
            &key,
            Some(json!({
                "series": [
                    {
                        "id": first,
                        "monitored": false,
                        "seasons": [{ "seasonNumber": 1, "monitored": false }],
                    },
                    { "id": 9999, "monitored": false },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);
    let season_one = one["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["seasonNumber"] == 1)
        .unwrap();
    assert_eq!(season_one["monitored"], true);
    assert_eq!(season_one["episodes"][0]["monitored"], true);

    // The same holds when the later entry names a season the second
    // series does not have.
    let (status, _) = lib
        .app
        .compat(
            Method::POST,
            "/sonarr/api/v3/seasonpass",
            &key,
            Some(json!({
                "series": [
                    {
                        "id": first,
                        "monitored": false,
                        "seasons": [{ "seasonNumber": 1, "monitored": false }],
                    },
                    {
                        "id": second,
                        "monitored": false,
                        "seasons": [{ "seasonNumber": 99, "monitored": false }],
                    },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["monitored"], true);
    let (status, two) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{second}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(two["monitored"], true);
}

#[tokio::test]
async fn bulk_delete_movies_deletes_titles_refuses_active_downloads_and_removes_folders() {
    let lib = library().await;
    let first = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;
    let active = seed_movie(&lib, lib.root, 102, "Beta", &[]).await;
    let third = seed_movie(&lib, lib.root, 103, "Gamma", &[]).await;
    let root = std::path::Path::new(&lib.root_path);
    let alpha = root.join("Alpha (2020)");
    let beta = root.join("Beta (2020)");
    let gamma = root.join("Gamma (2020)");
    for (folder, file) in [
        (&alpha, "Alpha.mkv"),
        (&beta, "Beta.mkv"),
        (&gamma, "Gamma.mkv"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(file), b"video").unwrap();
    }
    db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: active,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-beta".into(),
            release_title: "Beta.2020.1080p.BluRay-GRP".into(),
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
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({
                "ids": [first, active, third, first],
                "deleteFiles": true,
                "addImportExclusion": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["deleted"],
        json!([
            { "id": first, "title": "Alpha" },
            { "id": third, "title": "Gamma" },
        ])
    );
    let refused = reply["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{reply}");
    assert_eq!(refused[0]["id"], active);
    assert_eq!(refused[0]["title"], "Beta");
    assert_eq!(refused[0]["code"], "active_downloads");
    let message = refused[0]["message"].as_str().unwrap_or_default();
    assert!(message.contains("Beta.2020.1080p.BluRay-GRP"), "{message}");
    assert!(message.contains("downloading"), "{message}");

    for (id, tmdb_id) in [(first, 101), (third, 103)] {
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/movies/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            db::import_exclusions::is_movie_excluded(&lib.app.state.db, tmdb_id)
                .await
                .unwrap()
        );
    }
    assert!(!alpha.exists());
    assert!(!gamma.exists());
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{active}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["title"], "Beta");
    assert!(beta.join("Beta.mkv").exists());
    assert!(
        !db::import_exclusions::is_movie_excluded(&lib.app.state.db, 102)
            .await
            .unwrap()
    );
    let (rows, total) = db::audit::list(
        &lib.app.state.db,
        &db::audit::Filter {
            action: Some("movie.deleted".into()),
            ..Default::default()
        },
        1,
        10,
    )
    .await
    .unwrap();
    assert_eq!(total, 2, "{rows:?}");
    let targets: Vec<Option<String>> = rows.iter().map(|row| row.target_id.clone()).collect();
    assert!(targets.contains(&Some(first.to_string())), "{targets:?}");
    assert!(targets.contains(&Some(third.to_string())), "{targets:?}");
    assert!(!targets.contains(&Some(active.to_string())), "{targets:?}");
}

#[tokio::test]
async fn bulk_delete_movies_keeps_folders_and_exclusions_by_default() {
    let lib = library().await;
    let movie = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;
    let folder = std::path::Path::new(&lib.root_path).join("Alpha (2020)");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Alpha.mkv"), b"video").unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({ "ids": [movie] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["deleted"], json!([{ "id": movie, "title": "Alpha" }]));
    assert!(reply["refused"].as_array().unwrap().is_empty());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(folder.join("Alpha.mkv").exists());
    assert!(
        !db::import_exclusions::is_movie_excluded(&lib.app.state.db, 101)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn bulk_deleting_movies_and_shows_does_not_remove_torrents() {
    let lib = library().await;
    let qb = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&qb)
        .await;
    let client_id = db::download_clients::create(
        &lib.app.state.db,
        db::download_clients::Values {
            name: "qBit".into(),
            kind: "qbittorrent".into(),
            url: qb.uri(),
            username: None,
            password: None,
            api_key: None,
            category: "unseenarr".into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: true,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap()
    .model
    .id;
    let movie = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;
    let show = seed_show(&lib, 1001, "Alpha Show", &[1]).await;
    let obligation =
        SeedObligation::new(Some(1.5), Some(172_800), SeedRule::Both).expect("obligation");
    db::downloads::create_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: movie,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "a".repeat(40),
            release_title: "Alpha.2020.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();
    let episodes = db::shows::episodes_of_shows(&lib.app.state.db, &[show])
        .await
        .unwrap();
    db::downloads::create_for_show_with_client_item_added_flags_and_obligation(
        &lib.app.state.db,
        db::downloads::NewShowDownload {
            show_id: show,
            show_profile_id: None,
            episode_ids: vec![episodes[0].id],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "b".repeat(40),
            release_title: "Alpha.Show.S01E01.1080p.WEB-DL".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "imported".into(),
        },
        false,
        &[],
        Some(&obligation),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({ "ids": [movie] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["deleted"].as_array().unwrap().len(), 1, "{reply}");
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(json!({ "ids": [show] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["deleted"].as_array().unwrap().len(), 1, "{reply}");
    assert!(qb.received_requests().await.unwrap_or_default().is_empty());
    qb.verify().await;
}

#[tokio::test]
async fn bulk_delete_movies_validates_ids_scope_and_permissions() {
    let lib = library().await;
    let movie = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;
    let folder = std::path::Path::new(&lib.root_path).join("Alpha (2020)");
    std::fs::create_dir_all(&folder).unwrap();

    let reader = lib
        .app
        .member("reader@example.com", &["library:read"], &[])
        .await;
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(&reader),
            Some(json!({ "ids": [movie] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for body in [
        json!({ "ids": [] }),
        json!({ "ids": [0] }),
        json!({ "ids": [movie, -1] }),
    ] {
        let (status, reply) = lib
            .app
            .owner(
                Method::POST,
                "/api/v1/movies/bulk-delete",
                Some(body.clone()),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body} -> {reply}"
        );
    }

    // One missing id refuses the whole request and deletes nothing.
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({ "ids": [movie, 9999], "deleteFiles": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(folder.exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let (kids_lib_id, kids_root) = add_library(&lib, "Kids", "kids").await;
    let kids_movie = seed_movie(&lib, kids_root, 202, "Kids Film", &[]).await;
    let deleter = lib
        .app
        .member("deleter@example.com", &["library:delete"], &[kids_lib_id])
        .await;

    // A title outside the caller's library refuses the whole request and
    // leaves the in-scope title alone too.
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(&deleter),
            Some(json!({ "ids": [kids_movie, movie] })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for id in [movie, kids_movie] {
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/movies/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(&deleter),
            Some(json!({ "ids": [kids_movie] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["deleted"],
        json!([{ "id": kids_movie, "title": "Kids Film" }])
    );
    assert!(reply["refused"].as_array().unwrap().is_empty());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{kids_movie}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(folder.exists());
}

#[tokio::test]
async fn bulk_delete_shows_deletes_titles_refuses_active_downloads_and_removes_folders() {
    let lib = library().await;
    let first = seed_show(&lib, 1001, "Alpha Show", &[1]).await;
    let active = seed_show(&lib, 1002, "Beta Show", &[1]).await;
    let third = seed_show(&lib, 1003, "Gamma Show", &[1]).await;
    let root = std::path::Path::new(&lib.root_path);
    let alpha = root.join("Alpha Show (2020)");
    let beta = root.join("Beta Show (2020)");
    let gamma = root.join("Gamma Show (2020)");
    for (folder, file) in [
        (&alpha, "Alpha.mkv"),
        (&beta, "Beta.mkv"),
        (&gamma, "Gamma.mkv"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(file), b"video").unwrap();
    }
    let episodes = db::shows::episodes_of_shows(&lib.app.state.db, &[active])
        .await
        .unwrap();
    db::downloads::create_for_show(
        &lib.app.state.db,
        db::downloads::NewShowDownload {
            show_id: active,
            show_profile_id: None,
            episode_ids: vec![episodes[0].id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-beta-show".into(),
            release_title: "Beta.Show.S01E01.1080p.WEB-DL-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(json!({
                "ids": [first, active, third, first],
                "deleteFiles": true,
                "addImportExclusion": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["deleted"],
        json!([
            { "id": first, "title": "Alpha Show" },
            { "id": third, "title": "Gamma Show" },
        ])
    );
    let refused = reply["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{reply}");
    assert_eq!(refused[0]["id"], active);
    assert_eq!(refused[0]["title"], "Beta Show");
    assert_eq!(refused[0]["code"], "active_downloads");
    let message = refused[0]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Beta.Show.S01E01.1080p.WEB-DL-GRP"),
        "{message}"
    );
    assert!(message.contains("queued"), "{message}");

    for id in [first, third] {
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/shows/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert!(!alpha.exists());
    assert!(!gamma.exists());
    let (status, one) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{active}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["title"], "Beta Show");
    assert!(beta.join("Beta.mkv").exists());
    assert!(
        db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1001), None)
            .await
            .unwrap()
    );
    assert!(
        db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1003), None)
            .await
            .unwrap()
    );
    assert!(
        !db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1002), None)
            .await
            .unwrap()
    );
    let (rows, total) = db::audit::list(
        &lib.app.state.db,
        &db::audit::Filter {
            action: Some("show.deleted".into()),
            ..Default::default()
        },
        1,
        10,
    )
    .await
    .unwrap();
    assert_eq!(total, 2, "{rows:?}");
    let targets: Vec<Option<String>> = rows.iter().map(|row| row.target_id.clone()).collect();
    assert!(targets.contains(&Some(first.to_string())), "{targets:?}");
    assert!(targets.contains(&Some(third.to_string())), "{targets:?}");
    assert!(!targets.contains(&Some(active.to_string())), "{targets:?}");
}

#[tokio::test]
async fn bulk_delete_shows_validates_ids_scope_and_permissions() {
    let lib = library().await;
    let show = seed_show(&lib, 1001, "Alpha Show", &[1]).await;
    let folder = std::path::Path::new(&lib.root_path).join("Alpha Show (2020)");
    std::fs::create_dir_all(&folder).unwrap();

    let reader = lib
        .app
        .member("reader@example.com", &["library:read"], &[])
        .await;
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(&reader),
            Some(json!({ "ids": [show] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for body in [
        json!({ "ids": [] }),
        json!({ "ids": [0] }),
        json!({ "ids": [show, -1] }),
    ] {
        let (status, reply) = lib
            .app
            .owner(
                Method::POST,
                "/api/v1/shows/bulk-delete",
                Some(body.clone()),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body} -> {reply}"
        );
    }

    // One missing id refuses the whole request and deletes nothing.
    let (status, _) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(json!({ "ids": [show, 9999], "deleteFiles": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(folder.exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let (kids_lib_id, kids_root) = add_library(&lib, "Kids", "kids").await;
    let kids_show = seed_show_in(&lib, kids_root, 2002, "Kids Show", &[1]).await;
    let deleter = lib
        .app
        .member("deleter@example.com", &["library:delete"], &[kids_lib_id])
        .await;

    // A title outside the caller's library refuses the whole request and
    // leaves the in-scope title alone too.
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(&deleter),
            Some(json!({ "ids": [kids_show, show] })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for id in [show, kids_show] {
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/shows/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(&deleter),
            Some(json!({ "ids": [kids_show] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["deleted"],
        json!([{ "id": kids_show, "title": "Kids Show" }])
    );
    assert!(reply["refused"].as_array().unwrap().is_empty());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{kids_show}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(folder.exists());
    assert!(
        !db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1001), None)
            .await
            .unwrap()
    );
    assert!(
        !db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(2002), None)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn bulk_delete_shows_keeps_folders_and_exclusions_by_default() {
    let lib = library().await;
    let show = seed_show(&lib, 1001, "Alpha Show", &[1]).await;
    let folder = std::path::Path::new(&lib.root_path).join("Alpha Show (2020)");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Alpha.mkv"), b"video").unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(json!({ "ids": [show] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["deleted"],
        json!([{ "id": show, "title": "Alpha Show" }])
    );
    assert!(reply["refused"].as_array().unwrap().is_empty());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(folder.join("Alpha.mkv").exists());
    assert!(
        !db::import_exclusions::is_show_excluded(&lib.app.state.db, Some(1001), None)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn bulk_delete_movies_keeps_a_shared_folder_when_another_title_is_refused() {
    let lib = library().await;
    let kept = seed_movie(&lib, lib.root, 101, "Kept", &[]).await;
    let other = seed_movie(&lib, lib.root, 102, "Other", &[]).await;
    let model = db::movies::find(&lib.app.state.db, other)
        .await
        .unwrap()
        .unwrap()
        .model;
    let mut active: movies::ActiveModel = model.into();
    active.folder_name = Set("Kept (2020)".into());
    active.update(&lib.app.state.db).await.unwrap();
    let folder = std::path::Path::new(&lib.root_path).join("Kept (2020)");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Kept.mkv"), b"video").unwrap();
    db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: kept,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-kept".into(),
            release_title: "Kept.2020.1080p.BluRay-GRP".into(),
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
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({ "ids": [kept, other], "deleteFiles": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["deleted"], json!([{ "id": other, "title": "Other" }]));
    let refused = reply["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{reply}");
    assert_eq!(refused[0]["id"], kept);
    assert_eq!(refused[0]["code"], "active_downloads");
    assert!(folder.join("Kept.mkv").exists());
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{kept}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn bulk_delete_movies_checks_delete_files_scope_before_deleting_anything() {
    let lib = library().await;
    let safe = seed_movie(&lib, lib.root, 101, "Safe", &[]).await;
    let exposed = seed_movie(&lib, lib.root, 102, "Exposed", &[]).await;
    let safe_dir = std::path::Path::new(&lib.root_path).join("Safe (2020)");
    let exposed_dir = std::path::Path::new(&lib.root_path).join("Exposed (2020)");
    for folder in [&safe_dir, &exposed_dir] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("video.mkv"), b"video").unwrap();
    }
    let (_kids_lib, _kids_root) = add_library(&lib, "Kids", "kids-scope").await;
    let kids_dir = lib.app._dir.path().join("kids-scope");
    let outside = kids_dir.join("outside.mkv");
    std::fs::write(&outside, b"video").unwrap();
    movie_files::ActiveModel {
        movie_id: Set(exposed),
        relative_path: Set(outside.to_string_lossy().into_owned()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let deleter = lib
        .app
        .member("deleter@example.com", &["library:delete"], &[default_lib])
        .await;

    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(&deleter),
            Some(json!({ "ids": [safe, exposed], "deleteFiles": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    for id in [safe, exposed] {
        let (status, _) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/movies/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{id}");
    }
    assert!(safe_dir.join("video.mkv").exists());
    assert!(exposed_dir.join("video.mkv").exists());
    assert!(outside.exists());
}

#[tokio::test]
async fn bulk_delete_keeps_a_title_when_its_exclusion_insert_fails() {
    let lib = library().await;
    let movie = seed_movie(&lib, lib.root, 101, "Alpha", &[]).await;
    let show = seed_show(&lib, 1001, "Alpha Show", &[1]).await;
    lib.app
        .state
        .db
        .execute_unprepared(
            "CREATE TRIGGER refuse_exclusion BEFORE INSERT ON import_exclusions \
             BEGIN SELECT RAISE(ABORT, 'no exclusion'); END;",
        )
        .await
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies/bulk-delete",
            Some(json!({ "ids": [movie], "addImportExclusion": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let refused = reply["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{reply}");
    assert_eq!(refused[0]["id"], movie);
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows/bulk-delete",
            Some(json!({ "ids": [show], "addImportExclusion": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let refused = reply["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{reply}");
    assert_eq!(refused[0]["id"], show);
    let (status, _) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}
