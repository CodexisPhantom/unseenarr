//! Integration and contract tests for Radarr v3 compat movie read endpoints:
//! `GET /movie`, `GET /movie?tmdbId=`, `GET /movie/{id}`, and
//! `GET /movie/lookup` with `tmdb:`, `imdb:` and text terms (issues #77
//! and #365, docs/14-compatibility.md).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use api::{AppState, router};
use arr_compat::radarr::RADARR_VERSION;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, PaginatorTrait, Set};
use db::entities::{
    collections, media_requests, movie_files, movie_profiles, movie_tags, movies, quality_profiles,
    role_permissions, roles, root_folders, tags, user_role_libraries, user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::quality::Quality;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const TMDB_KEY: &str = "fixture-key-0123456789abcdef";
const TMDB_MOVIE_603: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const TMDB_NOT_FOUND: &str = include_str!("../../../fixtures/tmdb/error_not_found.json");
const TMDB_SEARCH_MATRIX: &str = include_str!("../../../fixtures/tmdb/search_movie.json");
const TMDB_FIND_IMDB: &str = include_str!("../../../fixtures/tmdb/find_imdb.json");
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const EMPTY_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel></channel></rss>
"#;

const NULL_OBJECTS: [&str; 2] = ["MovieResource.movieFile", "MovieResource.collection"];

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    content_type: String,
    body: Value,
}

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(tmdb_url: Option<String>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        if let Some(url) = tmdb_url {
            state.tmdb_base_url = url;
        }
        let router = router(state.clone());
        let mut app = Self {
            router,
            state,
            owner: String::new(),
            _dir: dir,
        };
        let setup = json!({
            "name": "Owner",
            "email": "owner@example.com",
            "password": PASSWORD,
        });
        let response = app
            .router
            .clone()
            .oneshot(
                Request::post("/api/v1/setup")
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(setup.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        app.owner = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        app
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            content_type,
            body,
        }
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let response = self
            .router
            .clone()
            .oneshot(
                Request::post("/api/auth/sign-up/email")
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        let user_id = payload["user"]["id"].as_str().unwrap().to_owned();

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
        cookie
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let body = json!({ "name": "Seerr", "permissions": permissions });
        let reply = self
            .send(
                Request::post("/api/v1/me/api-keys")
                    .header(header::HOST, HOST)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["key"].as_str().unwrap().to_owned()
    }

    async fn configure_tmdb_key(&self) {
        db::settings::set_secret(
            &self.state.db,
            &self.state.secrets,
            "tmdb.api_key",
            &db::secret::Secret::new(TMDB_KEY),
        )
        .await
        .unwrap();
    }
}

fn req(uri: &str, api_key: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::HOST, HOST)
        .header("X-Api-Key", api_key)
        .body(Body::empty())
        .unwrap()
}

fn post_json(uri: &str, api_key: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Api-Key", api_key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn put_json(uri: &str, api_key: &str, body: Value) -> Request<Body> {
    Request::put(uri)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Api-Key", api_key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn delete_req(uri: &str, api_key: &str) -> Request<Body> {
    Request::delete(uri)
        .header(header::HOST, HOST)
        .header("X-Api-Key", api_key)
        .body(Body::empty())
        .unwrap()
}

fn native_get(uri: String, cookie: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::HOST, HOST)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn owner_post(uri: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Like `App::member`, but the role is scoped to `library_ids` only.
async fn scoped_member(
    app: &App,
    email: &str,
    permissions: &[&str],
    library_ids: &[i32],
) -> (String, String) {
    app.state.policy.admit_next_signup(email);
    let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
    let response = app
        .router
        .clone()
        .oneshot(
            Request::post("/api/auth/sign-up/email")
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|cookie| cookie.contains("session_token="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    let user_id = payload["user"]["id"].as_str().unwrap().to_owned();

    let role = roles::ActiveModel {
        name: Set(format!("Role of {email}")),
        is_owner: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for permission in permissions {
        role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set((*permission).into()),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    user_roles::ActiveModel {
        user_id: Set(user_id.clone()),
        role_id: Set(role.id),
        all_libraries: Set(false),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for library_id in library_ids {
        user_role_libraries::ActiveModel {
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            library_id: Set(*library_id),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    (user_id, cookie)
}

/// Adds a second scoped role to a user that already has a scoped role.
async fn add_scoped_role(app: &App, user_id: &str, permissions: &[&str], library_ids: &[i32]) {
    let role = roles::ActiveModel {
        name: Set(format!("Additional scoped role of {user_id}")),
        is_owner: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for permission in permissions {
        role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set((*permission).into()),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    user_roles::ActiveModel {
        user_id: Set(user_id.to_owned()),
        role_id: Set(role.id),
        all_libraries: Set(false),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for library_id in library_ids {
        user_role_libraries::ActiveModel {
            user_id: Set(user_id.to_owned()),
            role_id: Set(role.id),
            library_id: Set(*library_id),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
}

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

async fn add_indexer(app: &App, server: &MockServer) {
    let reply = app
        .send(owner_post(
            "/api/v1/indexers",
            &app.owner,
            json!({
                "name": "Alpha",
                "url": server.uri(),
                "apiKey": "indexer-key",
                "categories": [2000],
            }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.body);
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

struct SchemaChecker {
    document: Value,
}

impl SchemaChecker {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/radarr")
            .join(format!("openapi-{RADARR_VERSION}.json"));
        let text = std::fs::read_to_string(path).expect("pinned radarr openapi schema");
        Self {
            document: serde_json::from_str(&text).expect("valid json"),
        }
    }

    fn schema(&self, name: &str) -> &Value {
        &self.document["components"]["schemas"][name]
    }

    fn problems(&self, name: &str, value: &Value, require_all_fields: bool) -> Vec<String> {
        let mut found = Vec::new();
        self.check(
            self.schema(name),
            value,
            name,
            name,
            require_all_fields,
            &mut found,
        );
        found
    }

    fn check(
        &self,
        schema: &Value,
        value: &Value,
        owner: &str,
        path: &str,
        require_all_fields: bool,
        found: &mut Vec<String>,
    ) {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().unwrap();
            return self.check(
                self.schema(name),
                value,
                name,
                path,
                require_all_fields,
                found,
            );
        }
        if value.is_null() {
            if schema["nullable"] != true {
                found.push(format!("{path}: null where schema is not nullable"));
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                found.push(format!("{path}: {value} is not in enum {allowed:?}"));
            }
            return;
        }
        let kind = schema.get("type").and_then(Value::as_str);
        let format = schema.get("format").and_then(Value::as_str);
        let fits = match kind {
            None => true,
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("number") => value.is_number(),
            Some("integer") => match format {
                Some("int32") => value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
                _ => value.is_i64() || value.is_u64(),
            },
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            Some(other) => panic!("{path}: unexpected schema type {other}"),
        };
        if !fits {
            found.push(format!(
                "{path}: {value} does not match {kind:?} {format:?}"
            ));
            return;
        }
        match (kind, format, value) {
            (Some("string"), Some("date-time"), Value::String(text))
                if chrono::DateTime::parse_from_rfc3339(text).is_err() =>
            {
                found.push(format!("{path}: {text:?} is not RFC 3339"));
            }
            (Some("array"), _, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    self.check(
                        &schema["items"],
                        item,
                        owner,
                        &format!("{path}[{index}]"),
                        require_all_fields,
                        found,
                    );
                }
            }
            (Some("object"), _, Value::Object(map)) => {
                let properties = schema["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                for (key, sub) in &properties {
                    match map.get(key) {
                        None if require_all_fields => {
                            found.push(format!("{path}.{key}: missing"));
                        }
                        None => {}
                        Some(Value::Null)
                            if NULL_OBJECTS.contains(&format!("{owner}.{key}").as_str()) => {}
                        Some(inner) => self.check(
                            sub,
                            inner,
                            owner,
                            &format!("{path}.{key}"),
                            require_all_fields,
                            found,
                        ),
                    }
                }
                if schema["additionalProperties"] == false {
                    for key in map.keys().filter(|key| !properties.contains_key(*key)) {
                        found.push(format!("{path}.{key}: not in schema"));
                    }
                }
            }
            _ => {}
        }
    }
}

async fn seed_profile(app: &App, name: &str) -> i32 {
    quality_profiles::ActiveModel {
        name: Set(name.to_owned()),
        upgrade_allowed: Set(true),
        cutoff_quality_id: Set(Quality::Bluray1080p.id()),
        items: Set(json!([])),
        language: Set("en".to_owned()),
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
    .id
}

async fn seed_root_folder(app: &App, folder_path: &str) -> i32 {
    root_folders::ActiveModel {
        path: Set(folder_path.to_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
async fn list_get_and_filter_movies_for_seerr_library_scan() {
    let app = App::new(None).await;
    let key = app.create_key(&app.owner, &["library:read"]).await;
    let checker = SchemaChecker::new();

    // Empty library returns [].
    let empty = app.send(req("/radarr/api/v3/movie", &key)).await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.body, json!([]));

    let root = seed_root_folder(&app, "/media/movies").await;
    let primary_qp = seed_profile(&app, "Custom-1080p").await;
    let secondary_qp = seed_profile(&app, "Custom-4K").await;

    let collection = collections::ActiveModel {
        tmdb_id: Set(2344),
        title: Set("The Matrix Collection".to_owned()),
        sort_title: Set("matrix collection".to_owned()),
        monitored: Set(false),
        minimum_availability: Set("released".to_owned()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let tag = tags::ActiveModel {
        label: Set("seerr-user".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    // Adopted movie with primary profile file, secondary profile file, and an
    // unmanaged file: compat API must expose only the primary profile + file.
    let adopted = movies::ActiveModel {
        tmdb_id: Set(603),
        imdb_id: Set(Some("tt0133093".to_owned())),
        title: Set("The Matrix".to_owned()),
        original_title: Set(Some("The Matrix".to_owned())),
        sort_title: Set("matrix".to_owned()),
        year: Set(1999),
        overview: Set(Some("A hacker learns the truth.".to_owned())),
        runtime: Set(Some(136)),
        status: Set("released".to_owned()),
        in_cinemas: Set(Some("1999-03-30".to_owned())),
        digital_release: Set(Some("2004-09-21T00:00:00Z".to_owned())),
        physical_release: Set(None),
        poster_path: Set(Some("/poster.jpg".to_owned())),
        genres: Set(json!(["Action", "Science Fiction"])),
        collection_id: Set(Some(collection.id)),
        root_folder_id: Set(root),
        folder_name: Set("The Matrix (1999)".to_owned()),
        monitored: Set(true),
        minimum_availability: Set("released".to_owned()),
        added_at: Set("2026-11-16T20:15:13Z".to_owned()),
        updated_at: Set("2026-11-16T20:15:13Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let primary_link = movie_profiles::ActiveModel {
        movie_id: Set(adopted.id),
        quality_profile_id: Set(primary_qp),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let secondary_link = movie_profiles::ActiveModel {
        movie_id: Set(adopted.id),
        quality_profile_id: Set(secondary_qp),
        is_primary: Set(false),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let primary_file = movie_files::ActiveModel {
        movie_id: Set(adopted.id),
        relative_path: Set("The Matrix (1999) Bluray-1080p.mkv".to_owned()),
        size: Set(8_000_000_000),
        quality_id: Set(Quality::Bluray1080p.id()),
        release_group: Set(Some("SPARKS".to_owned())),
        edition: Set(None),
        scene_name: Set(Some("The.Matrix.1999.1080p.BluRay.x264-SPARKS".to_owned())),
        media_info: Set(None),
        languages: Set(Some(json!(["en"]))),
        movie_profile_id: Set(Some(primary_link.id)),
        added_at: Set("2026-11-17T08:00:00Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    // Secondary profile file and unmanaged file should not leak into compat.
    movie_files::ActiveModel {
        movie_id: Set(adopted.id),
        relative_path: Set("The Matrix (1999) Remux-2160p.mkv".to_owned()),
        size: Set(50_000_000_000),
        quality_id: Set(Quality::Remux2160p.id()),
        movie_profile_id: Set(Some(secondary_link.id)),
        added_at: Set("2026-11-17T09:00:00Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    movie_files::ActiveModel {
        movie_id: Set(adopted.id),
        relative_path: Set("extra.mkv".to_owned()),
        size: Set(1_000_000),
        quality_id: Set(Quality::Unknown.id()),
        movie_profile_id: Set(None),
        added_at: Set("2026-11-17T09:30:00Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    movie_tags::ActiveModel {
        movie_id: Set(adopted.id),
        tag_id: Set(tag.id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    // Second movie: unreleased, no file, no collection.
    let unreleased = movies::ActiveModel {
        tmdb_id: Set(999_001),
        title: Set("Future Film".to_owned()),
        sort_title: Set("future film".to_owned()),
        year: Set(2035),
        status: Set("announced".to_owned()),
        in_cinemas: Set(Some("2035-06-01".to_owned())),
        digital_release: Set(Some("2035-09-01".to_owned())),
        root_folder_id: Set(root),
        folder_name: Set("Future Film (2035)".to_owned()),
        monitored: Set(true),
        minimum_availability: Set("released".to_owned()),
        added_at: Set("2026-11-20T12:00:00Z".to_owned()),
        updated_at: Set("2026-11-20T12:00:00Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    movie_profiles::ActiveModel {
        movie_id: Set(unreleased.id),
        quality_profile_id: Set(primary_qp),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    // 1. GET /movie (Seerr library scan, including ignored options).
    let list = app
        .send(req("/radarr/api/v3/Movie?excludeLocalCovers=true", &key))
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let items = list.body.as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        let problems = checker.problems("MovieResource", item, true);
        assert!(problems.is_empty(), "{problems:#?}");
    }

    // Sorted by sort_title: "future film" before "matrix".
    let future_json = &items[0];
    assert_eq!(future_json["id"], unreleased.id);
    assert_eq!(future_json["tmdbId"], 999_001);
    assert_eq!(future_json["isAvailable"], false);
    assert_eq!(future_json["hasFile"], false);
    assert_eq!(future_json["movieFile"], Value::Null);
    assert_eq!(future_json["collection"], Value::Null);

    let matrix_json = &items[1];
    assert_eq!(matrix_json["id"], adopted.id);
    assert_eq!(matrix_json["tmdbId"], 603);
    assert_eq!(matrix_json["imdbId"], "tt0133093");
    assert_eq!(matrix_json["titleSlug"], "603");
    assert_eq!(matrix_json["isAvailable"], true);
    assert_eq!(matrix_json["hasFile"], true);
    assert_eq!(matrix_json["qualityProfileId"], primary_qp);
    assert_eq!(matrix_json["movieFileId"], primary_file.id);
    assert_eq!(matrix_json["sizeOnDisk"], 8_000_000_000_i64);
    assert_eq!(matrix_json["path"], "/media/movies/The Matrix (1999)");
    assert_eq!(matrix_json["folderName"], "/media/movies/The Matrix (1999)");
    assert_eq!(matrix_json["rootFolderPath"], "/media/movies");
    assert_eq!(matrix_json["tags"], json!([tag.id]));
    assert_eq!(matrix_json["genres"], json!(["Action", "Science Fiction"]));
    assert_eq!(
        matrix_json["collection"],
        json!({ "title": "The Matrix Collection", "tmdbId": 2344 })
    );
    assert_eq!(matrix_json["movieFile"]["id"], primary_file.id);
    assert_eq!(matrix_json["movieFile"]["movieId"], adopted.id);
    assert_eq!(
        matrix_json["movieFile"]["relativePath"],
        "The Matrix (1999) Bluray-1080p.mkv"
    );
    assert_eq!(
        matrix_json["movieFile"]["path"],
        "/media/movies/The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv"
    );
    assert_eq!(
        matrix_json["movieFile"]["quality"]["quality"]["name"],
        "Bluray-1080p"
    );
    assert_eq!(matrix_json["movieFile"]["languages"][0]["id"], 1);
    assert_eq!(matrix_json["movieFile"]["languages"][0]["name"], "English");

    // 2. GET /movie?tmdbId=603 and ?tmdbId=404404.
    let by_tmdb = app.send(req("/radarr/api/v3/movie?tmdbId=603", &key)).await;
    assert_eq!(by_tmdb.status, StatusCode::OK);
    assert_eq!(by_tmdb.body.as_array().unwrap().len(), 1);
    assert_eq!(by_tmdb.body[0]["id"], adopted.id);
    assert!(
        checker
            .problems("MovieResource", &by_tmdb.body[0], true)
            .is_empty()
    );

    let missing_tmdb = app
        .send(req("/radarr/api/v3/movie?tmdbId=404404", &key))
        .await;
    assert_eq!(missing_tmdb.status, StatusCode::OK);
    assert_eq!(missing_tmdb.body, json!([]));

    let bad_tmdb = app
        .send(req("/radarr/api/v3/movie?tmdbId=notanumber", &key))
        .await;
    assert_eq!(bad_tmdb.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_tmdb.body[0]["propertyName"], "tmdbId");

    // 3. GET /movie/{id}.
    let single = app
        .send(req(&format!("/radarr/api/v3/movie/{}", adopted.id), &key))
        .await;
    assert_eq!(single.status, StatusCode::OK);
    assert_eq!(single.body["id"], adopted.id);
    assert_eq!(single.body["tmdbId"], 603);
    assert!(
        checker
            .problems("MovieResource", &single.body, true)
            .is_empty()
    );

    let not_found = app.send(req("/radarr/api/v3/movie/99999", &key)).await;
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(not_found.body, json!({ "message": "NotFound" }));

    let invalid_id = app.send(req("/radarr/api/v3/movie/abc", &key)).await;
    assert_eq!(invalid_id.status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_id.content_type, "application/json");
    assert_eq!(invalid_id.body[0]["propertyName"], "id");
    assert_eq!(invalid_id.body[0]["attemptedValue"], Value::Null);
}

#[tokio::test]
async fn movie_resources_keep_a_stored_file_path_outside_the_movie_folder() {
    let app = App::new(None).await;
    let key = app.create_key(&app.owner, &["library:read"]).await;
    let root = seed_root_folder(&app, "/media/movies").await;
    let qp = seed_profile(&app, "Outside-1080p").await;
    let movie = movies::ActiveModel {
        tmdb_id: Set(603),
        imdb_id: Set(Some("tt0133093".to_owned())),
        title: Set("The Matrix".to_owned()),
        original_title: Set(Some("The Matrix".to_owned())),
        sort_title: Set("matrix".to_owned()),
        year: Set(1999),
        overview: Set(Some("A hacker learns the truth.".to_owned())),
        runtime: Set(Some(136)),
        status: Set("released".to_owned()),
        minimum_availability: Set("released".to_owned()),
        root_folder_id: Set(root),
        folder_name: Set("The Matrix (1999)".to_owned()),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let link = movie_profiles::ActiveModel {
        movie_id: Set(movie.id),
        quality_profile_id: Set(qp),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    movie_files::ActiveModel {
        movie_id: Set(movie.id),
        relative_path: Set("/movies-4k/The Matrix (1999)/uhd.mkv".to_owned()),
        size: Set(5_000),
        quality_id: Set(Quality::Bluray1080p.id()),
        movie_profile_id: Set(Some(link.id)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let one = app
        .send(req(&format!("/radarr/api/v3/movie/{}", movie.id), &key))
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert_eq!(
        one.body["movieFile"]["path"],
        "/movies-4k/The Matrix (1999)/uhd.mkv"
    );
    assert_eq!(
        one.body["movieFile"]["relativePath"],
        "/movies-4k/The Matrix (1999)/uhd.mkv"
    );
    assert_eq!(one.body["path"], "/media/movies/The Matrix (1999)");

    let list = app.send(req("/radarr/api/v3/movie", &key)).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    assert_eq!(
        list.body[0]["movieFile"]["path"],
        "/movies-4k/The Matrix (1999)/uhd.mkv"
    );
}

#[tokio::test]
async fn lookup_returns_library_movie_with_id_or_tmdb_movie_without_id() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .and(query_param("api_key", TMDB_KEY))
        .respond_with(json_body(TMDB_MOVIE_603, 200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/1"))
        .and(query_param("api_key", TMDB_KEY))
        .respond_with(json_body(TMDB_NOT_FOUND, 404))
        .expect(1)
        .mount(&server)
        .await;
    // Text and IMDb lookups each run twice below: once outside the library
    // and once after the movie is added.
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .and(query_param("api_key", TMDB_KEY))
        .and(query_param("query", "matrix"))
        .respond_with(json_body(TMDB_SEARCH_MATRIX, 200))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/find/tt0133093"))
        .and(query_param("api_key", TMDB_KEY))
        .respond_with(json_body(TMDB_FIND_IMDB, 200))
        .expect(2)
        .mount(&server)
        .await;

    let app = App::new(Some(server.uri())).await;
    app.configure_tmdb_key().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;
    let checker = SchemaChecker::new();

    // 1. Outside the library: returns TMDB metadata WITHOUT `id`.
    let external = app
        .send(req("/radarr/api/v3/movie/lookup?term=tmdb:603", &key))
        .await;
    assert_eq!(external.status, StatusCode::OK, "{}", external.body);
    let results = external.body.as_array().unwrap();
    assert_eq!(results.len(), 1);
    let movie = &results[0];
    assert!(
        movie.get("id").is_none(),
        "external lookup must omit id: {movie}"
    );
    assert_eq!(movie["tmdbId"], 603);
    assert_eq!(movie["imdbId"], "tt0133093");
    assert_eq!(movie["title"], "The Matrix");
    assert_eq!(movie["year"], 1999);
    assert_eq!(movie["hasFile"], false);
    assert_eq!(movie["movieFile"], Value::Null);
    assert_eq!(movie["isAvailable"], true);
    assert_eq!(movie["path"], "");
    assert_eq!(movie["folderName"], "");
    assert_eq!(movie["added"], "0001-01-01T00:00:00Z");
    assert_eq!(
        movie["collection"],
        json!({ "title": "The Matrix Collection", "tmdbId": 2344 })
    );
    assert!(
        checker.problems("MovieResource", movie, false).is_empty(),
        "{:#?}",
        checker.problems("MovieResource", movie, false)
    );
    assert_eq!(
        checker.problems("MovieResource", movie, true),
        ["MovieResource.id: missing"]
    );

    // 2. TMDB 404 returns [].
    let not_found = app
        .send(req("/radarr/api/v3/movie/lookup?term=tmdb:1", &key))
        .await;
    assert_eq!(not_found.status, StatusCode::OK);
    assert_eq!(not_found.body, json!([]));

    // 2b. Text and IMDb terms outside the library: summaries without `id`.
    //     The IMDb term fills `imdbId`; a text search leaves it empty.
    let text_external = app
        .send(req("/radarr/api/v3/movie/lookup?term=matrix", &key))
        .await;
    assert_eq!(
        text_external.status,
        StatusCode::OK,
        "{}",
        text_external.body
    );
    let results = text_external.body.as_array().unwrap();
    assert_eq!(results.len(), 3);
    let movie = &results[0];
    assert!(movie.get("id").is_none(), "external text result: {movie}");
    assert_eq!(movie["tmdbId"], 603);
    assert_eq!(movie["title"], "The Matrix");
    assert_eq!(movie["year"], 1999);
    assert_eq!(movie["imdbId"], "");
    assert_eq!(movie["genres"], json!([]));
    assert_eq!(movie["hasFile"], false);
    assert_eq!(movie["inCinemas"], "1999-03-30T00:00:00Z");
    assert_eq!(results[1]["tmdbId"], 604);
    assert!(results[1].get("id").is_none(), "{}", results[1]);
    assert!(
        checker.problems("MovieResource", movie, false).is_empty(),
        "{:#?}",
        checker.problems("MovieResource", movie, false)
    );

    let imdb_external = app
        .send(req("/radarr/api/v3/movie/lookup?term=imdb:tt0133093", &key))
        .await;
    assert_eq!(
        imdb_external.status,
        StatusCode::OK,
        "{}",
        imdb_external.body
    );
    let results = imdb_external.body.as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].get("id").is_none(), "{}", results[0]);
    assert_eq!(results[0]["tmdbId"], 603);
    assert_eq!(results[0]["imdbId"], "tt0133093");

    // 3. Add the movie to the library; subsequent lookup returns the library
    //    record WITH its `id` without hitting TMDB again (expect(1) above).
    let root = seed_root_folder(&app, "/media/movies").await;
    let qp = seed_profile(&app, "Custom-Lookup-1080p").await;
    let stored = movies::ActiveModel {
        tmdb_id: Set(603),
        imdb_id: Set(Some("tt0133093".to_owned())),
        title: Set("The Matrix".to_owned()),
        sort_title: Set("matrix".to_owned()),
        year: Set(1999),
        status: Set("released".to_owned()),
        in_cinemas: Set(Some("1999-03-30".to_owned())),
        digital_release: Set(Some("2004-09-21".to_owned())),
        root_folder_id: Set(root),
        folder_name: Set("The Matrix (1999)".to_owned()),
        monitored: Set(true),
        minimum_availability: Set("released".to_owned()),
        added_at: Set("2026-11-16T20:15:13Z".to_owned()),
        updated_at: Set("2026-11-16T20:15:13Z".to_owned()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    movie_profiles::ActiveModel {
        movie_id: Set(stored.id),
        quality_profile_id: Set(qp),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let in_library = app
        .send(req("/Radarr/API/v3/Movie/Lookup?term=TMDB:603", &key))
        .await;
    assert_eq!(in_library.status, StatusCode::OK, "{}", in_library.body);
    let results = in_library.body.as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], stored.id);
    assert_eq!(results[0]["qualityProfileId"], qp);
    assert_eq!(results[0]["path"], "/media/movies/The Matrix (1999)");
    assert!(
        checker
            .problems("MovieResource", &results[0], true)
            .is_empty()
    );

    // 4. In the library, text and IMDb lookups return the library record
    //    for their hit and outside summaries for the rest. A `tvdb:` term
    //    matches nothing. Malformed or empty terms are 400 on `term`.
    let text_lookup = app
        .send(req("/radarr/api/v3/movie/lookup?term=matrix", &key))
        .await;
    assert_eq!(text_lookup.status, StatusCode::OK, "{}", text_lookup.body);
    let results = text_lookup.body.as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["id"], stored.id);
    assert_eq!(results[0]["qualityProfileId"], qp);
    assert!(results[1].get("id").is_none(), "{}", results[1]);
    assert_eq!(results[1]["tmdbId"], 604);

    let imdb_lookup = app
        .send(req("/radarr/api/v3/movie/lookup?term=imdb:tt0133093", &key))
        .await;
    assert_eq!(imdb_lookup.status, StatusCode::OK, "{}", imdb_lookup.body);
    let results = imdb_lookup.body.as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], stored.id);

    let tvdb_lookup = app
        .send(req("/radarr/api/v3/movie/lookup?term=tvdb:81189", &key))
        .await;
    assert_eq!(tvdb_lookup.status, StatusCode::OK, "{}", tvdb_lookup.body);
    assert_eq!(tvdb_lookup.body, json!([]));

    for bad_uri in [
        "/radarr/api/v3/movie/lookup",
        "/radarr/api/v3/movie/lookup?term=",
        "/radarr/api/v3/movie/lookup?term=tmdb:abc",
        "/radarr/api/v3/movie/lookup?term=imdb:tt",
        "/radarr/api/v3/movie/lookup?term=imdb:123",
        "/radarr/api/v3/movie/lookup?term=tvdb:abc",
    ] {
        let bad = app.send(req(bad_uri, &key)).await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{bad_uri}");
        assert_eq!(bad.body[0]["propertyName"], "term", "{bad_uri}");
    }
}

#[tokio::test]
async fn compat_movie_endpoints_require_library_read_permission() {
    let app = App::new(None).await;
    let cookie = app.member("noperms@example.com", &["profiles:read"]).await;
    let wrong_key = app.create_key(&cookie, &["profiles:read"]).await;

    for uri in [
        "/radarr/api/v3/movie",
        "/radarr/api/v3/movie?tmdbId=603",
        "/radarr/api/v3/movie/1",
        "/radarr/api/v3/movie/lookup?term=tmdb:603",
    ] {
        let forbidden = app.send(req(uri, &wrong_key)).await;
        assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(
            forbidden.body["requiredPermission"], "library:read",
            "{uri}"
        );

        let unauth = app
            .send(
                Request::get(uri)
                    .header(header::HOST, HOST)
                    .header(header::COOKIE, &app.owner)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(unauth.status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

/// A seeded library for the write tests: TMDB mock, root folder on a temp
/// dir, one profile, and a key with the given permissions.
struct WriteLib {
    app: App,
    key: String,
    root_id: i32,
    root_path: String,
    profile: i32,
    _dir: TempDir,
}

async fn write_lib(permissions: &[&str]) -> (WriteLib, MockServer) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .and(query_param("api_key", TMDB_KEY))
        .respond_with(json_body(TMDB_MOVIE_603, 200))
        .mount(&server)
        .await;
    let app = App::new(Some(server.uri())).await;
    app.configure_tmdb_key().await;
    let dir = tempfile::tempdir().unwrap();
    let root_path = dir.path().to_str().unwrap().to_owned();
    let root_id = seed_root_folder(&app, &root_path).await;
    let profile = seed_profile(&app, "Compat-Write-1080p").await;
    let key = app.create_key(&app.owner, permissions).await;
    (
        WriteLib {
            app,
            key,
            root_id,
            root_path,
            profile,
            _dir: dir,
        },
        server,
    )
}

async fn media_request_count(app: &App) -> u64 {
    media_requests::Entity::find()
        .count(&app.state.db)
        .await
        .unwrap()
}

fn seerr_add_body(lib: &WriteLib, monitored: bool, search: bool) -> Value {
    json!({
        "tmdbId": 603,
        "title": "The Matrix",
        "qualityProfileId": lib.profile,
        "profileId": lib.profile,
        "titleSlug": "603",
        "images": [],
        "monitored": monitored,
        "minimumAvailability": "released",
        "rootFolderPath": lib.root_path,
        "addOptions": { "searchForMovie": search },
    })
}

#[tokio::test]
async fn post_movie_adds_to_library_and_duplicate_is_a_400_validation() {
    let (lib, _server) = write_lib(&["library:add", "library:read"]).await;

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["tmdbId"], 603);
    assert_eq!(created.body["qualityProfileId"], lib.profile);
    assert_eq!(created.body["monitored"], true);
    let expected_path = std::path::Path::new(&lib.root_path)
        .join("The Matrix (1999)")
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        created.body["path"],
        serde_json::Value::String(expected_path)
    );
    assert_eq!(created.body["tags"], json!([]));
    // Genres come from the TMDB details fetched on add and are stored.
    assert_eq!(created.body["genres"], json!(["Action", "Science Fiction"]));
    let id = created.body["id"].as_i64().unwrap();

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
    assert_eq!(added[0].payload["movieId"], json!(id));
    assert_eq!(added[0].payload["tmdbId"], 603);
    assert_eq!(added[0].payload["title"], "The Matrix");
    assert_eq!(added[0].payload["year"], 1999);
    assert_eq!(added[0].payload["rootFolderId"], json!(lib.root_id));
    assert_eq!(added[0].payload["libraryId"], json!(library_id));
    assert_eq!(added[0].dedupe_key, Some(format!("movie:{id}")));
    assert_ne!(added[0].actor, "system");

    // Native view shows the movie in the library with the chosen profile.
    let native = lib
        .app
        .send(native_get(format!("/api/v1/movies/{id}"), &lib.app.owner))
        .await;
    assert_eq!(native.status, StatusCode::OK, "{native:?}");
    assert_eq!(native.body["tmdbId"], 603);
    assert_eq!(native.body["profiles"][0]["qualityProfileId"], lib.profile);

    // The compat read path agrees.
    let single = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(single.status, StatusCode::OK, "{}", single.body);
    assert_eq!(single.body["tmdbId"], 603);
    assert_eq!(single.body["genres"], json!(["Action", "Science Fiction"]));

    // A second add of the same TMDB id is a Radarr-shaped validation error,
    // not a 409 and not a 500.
    let duplicate = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(duplicate.status, StatusCode::BAD_REQUEST, "{duplicate:?}");
    let errors = duplicate.body.as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["propertyName"], "tmdbId");
    assert!(errors[0]["errorMessage"].as_str().is_some());
    assert_eq!(errors[0]["errorCode"], "MovieExistsValidator");
    assert_eq!(errors[0]["attemptedValue"], 603);
    assert_eq!(errors[0]["severity"], "error");
}

/// The exact request sequence Seerr drives against one server entry
/// (docs/14, "Seerr second-server behavior"), in one test (#80): connection
/// test, library scan, lookup, add, availability sync, `MoviesSearch`
/// command, queue read.
#[tokio::test]
async fn seerr_request_sequence_test_lookup_add_command_queue() {
    let (lib, _server) = write_lib(&[
        "settings:read",
        "profiles:read",
        "library:read",
        "library:add",
        "search:run",
        "queue:read",
    ])
    .await;

    // 1. Seerr's connection test: status, quality profiles, root folders.
    let status = lib
        .app
        .send(req("/radarr/api/v3/system/status", &lib.key))
        .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(status.body["appName"], "Radarr");
    assert!(
        !status.body["version"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );
    let profiles = lib
        .app
        .send(req("/radarr/api/v3/qualityprofile", &lib.key))
        .await;
    assert_eq!(profiles.status, StatusCode::OK, "{}", profiles.body);
    assert!(
        profiles
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|profile| profile["id"] == lib.profile),
        "{}",
        profiles.body
    );
    let folders = lib
        .app
        .send(req("/radarr/api/v3/rootfolder", &lib.key))
        .await;
    assert_eq!(folders.status, StatusCode::OK, "{}", folders.body);
    assert!(
        folders
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|folder| folder["path"] == lib.root_path),
        "{}",
        folders.body
    );

    // 2. Library scan before the request: the movie is not there yet.
    let scan = lib.app.send(req("/radarr/api/v3/movie", &lib.key)).await;
    assert_eq!(scan.status, StatusCode::OK, "{}", scan.body);
    assert_eq!(scan.body, json!([]));

    // 3. Lookup before every add: TMDB data without a library id.
    let lookup = lib
        .app
        .send(req("/radarr/api/v3/movie/lookup?term=tmdb:603", &lib.key))
        .await;
    assert_eq!(lookup.status, StatusCode::OK, "{}", lookup.body);
    let looked_up = &lookup.body.as_array().unwrap()[0];
    assert!(looked_up.get("id").is_none(), "{looked_up}");
    assert_eq!(looked_up["tmdbId"], 603);

    // 4. Seerr posts the lookup resource back as the add body.
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    // 5. Availability sync reads the movie by its compat id.
    let fetched = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.body);
    assert_eq!(fetched.body["tmdbId"], 603);
    assert_eq!(fetched.body["id"], id);

    // 6. The download tracker triggers the search as a command.
    let command = lib
        .app
        .send(post_json(
            "/radarr/api/v3/command",
            &lib.key,
            json!({ "name": "MoviesSearch", "movieIds": [id] }),
        ))
        .await;
    assert_eq!(command.status, StatusCode::CREATED, "{}", command.body);
    assert_eq!(command.body["name"], "MoviesSearch");
    assert_eq!(command.body["commandName"], "Movies Search");
    assert_eq!(command.body["status"], "queued");
    for key in ["body", "priority", "result", "queued", "trigger"] {
        assert!(command.body.get(key).is_some(), "command missing {key}");
    }

    // 7. Seerr's download tracker reads the paged queue.
    let queue = lib.app.send(req("/radarr/api/v3/queue", &lib.key)).await;
    assert_eq!(queue.status, StatusCode::OK, "{}", queue.body);
    for key in [
        "page",
        "pageSize",
        "sortKey",
        "sortDirection",
        "totalRecords",
        "records",
    ] {
        assert!(queue.body.get(key).is_some(), "queue missing {key}");
    }
    assert!(queue.body["records"].is_array());
}

#[tokio::test]
async fn post_movie_rejects_bad_input_and_wrong_keys() {
    let (lib, _server) = write_lib(&["library:add"]).await;

    // Unknown root folder is a 400 validation on rootFolderPath.
    let mut bad_root = seerr_add_body(&lib, true, false);
    bad_root["rootFolderPath"] = json!("/nope/missing");
    let bad = lib
        .app
        .send(post_json("/radarr/api/v3/movie", &lib.key, bad_root))
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{bad:?}");
    assert_eq!(bad.body[0]["propertyName"], "rootFolderPath");

    // A show root folder is refused on the Radarr add route.
    let show_dir = tempfile::tempdir().unwrap();
    let show_path = show_dir.path().to_string_lossy().into_owned();
    let reply = lib
        .app
        .send(owner_post(
            "/api/v1/root-folders",
            &lib.app.owner,
            json!({ "path": show_path, "mediaKind": "show" }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.body);
    let mut wrong_kind = seerr_add_body(&lib, true, false);
    wrong_kind["rootFolderPath"] = json!(show_path);
    let wrong = lib
        .app
        .send(post_json("/radarr/api/v3/movie", &lib.key, wrong_kind))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{wrong:?}");
    assert_eq!(wrong.body[0]["propertyName"], "rootFolderPath");
    assert_eq!(wrong.body[0]["errorCode"], "RootFolderValidator");
    assert!(
        wrong.body[0]["errorMessage"]
            .as_str()
            .unwrap()
            .contains("movie root folder"),
        "{wrong:?}"
    );
    assert!(
        db::movies::list(&lib.app.state.db)
            .await
            .unwrap()
            .is_empty()
    );

    // Malformed JSON is a 400 Radarr validation array, not a `{message}`.
    let malformed = lib
        .app
        .send(
            Request::post("/radarr/api/v3/movie")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Api-Key", &lib.key)
                .body(Body::from("{oops"))
                .unwrap(),
        )
        .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST, "{malformed:?}");
    let failures = malformed.body.as_array().expect("validation array");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["errorCode"], "JsonParseValidator");

    // Without `library:add` the route is forbidden.
    let cookie = lib
        .app
        .member("writer@example.com", &["library:read"])
        .await;
    let read_key = lib.app.create_key(&cookie, &["library:read"]).await;
    let forbidden = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &read_key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{forbidden:?}");
    assert_eq!(forbidden.body["requiredPermission"], "library:add");

    // Without a key the route is unauthorized.
    let unauth = lib
        .app
        .send(
            Request::post("/radarr/api/v3/movie")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(seerr_add_body(&lib, true, false).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED, "{unauth:?}");
    assert_eq!(unauth.body, json!({ "error": "Unauthorized" }));
}

// Pin for issue #398 (ADR 0013). Seerr approves in Seerr and then posts the
// movie. The compat add must stay a direct add under `library:add` and must
// never create a native request row, or Seerr gets a request where it
// expects a movie resource.
#[tokio::test]
async fn post_movie_with_library_add_adds_the_movie_and_creates_no_native_request() {
    let (lib, _server) = write_lib(&["library:add"]).await;
    assert_eq!(media_request_count(&lib.app).await, 0);

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["tmdbId"], 603);
    assert!(created.body["id"].as_i64().is_some_and(|id| id > 0));

    let stored = db::movies::find_movie_by_tmdb_id(&lib.app.state.db, 603)
        .await
        .unwrap();
    assert!(stored.is_some(), "the compat add must store the movie");
    assert_eq!(
        media_request_count(&lib.app).await,
        0,
        "a compat add must not create a native request"
    );
}

// The other half of the pin. A key that may create native requests but may
// not add to the library gets 403 from the compat add. The compat API never
// turns such a call into a native request either.
#[tokio::test]
async fn post_movie_with_requests_create_only_is_forbidden_and_creates_nothing() {
    let (lib, _server) = write_lib(&["requests:create"]).await;

    let forbidden = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{forbidden:?}");
    assert_eq!(forbidden.body["requiredPermission"], "library:add");

    let stored = db::movies::find_movie_by_tmdb_id(&lib.app.state.db, 603)
        .await
        .unwrap();
    assert!(
        stored.is_none(),
        "a forbidden compat add must not store a movie"
    );
    assert_eq!(
        media_request_count(&lib.app).await,
        0,
        "a forbidden compat add must not create a native request"
    );
}

#[tokio::test]
async fn post_movie_search_side_effect_needs_search_run_and_still_adds() {
    // `search:run` absent: the movie is still created and no search runs.
    let (lib, _server) = write_lib(&["library:add"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, true),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "a search ran without `search:run`"
    );

    // `search:run` present: creation succeeds and the spawned search reaches
    // the indexer without the request waiting for it.
    let (lib, _server) = write_lib(&["library:add", "search:run"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, true),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !search_reached_indexer(&indexer).await {
        assert!(
            Instant::now() < deadline,
            "search on add did not reach the indexer"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Unmonitored with `searchForMovie`: still a plain 201 create and no
    // search, even with `search:run`.
    let (lib, _server) = write_lib(&["library:add", "search:run"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, false, true),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["monitored"], false);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "an unmonitored add searched"
    );
}

#[tokio::test]
async fn compat_search_on_add_is_skipped_while_automation_is_paused() {
    let (lib, _server) = write_lib(&["library:add", "search:run", "library:read"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;
    db::settings::set_bool(&lib.app.state.db, "automation.paused", true)
        .await
        .unwrap();

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, true),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "compat search on add ran while automation is paused"
    );
    assert_eq!(
        db::settings::get_bool(&lib.app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn compat_movies_search_is_skipped_while_automation_is_paused() {
    let (lib, _server) = write_lib(&["library:add", "search:run", "library:read"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    db::settings::set_bool(&lib.app.state.db, "automation.paused", true)
        .await
        .unwrap();

    let command = lib
        .app
        .send(post_json(
            "/radarr/api/v3/command",
            &lib.key,
            json!({ "name": "MoviesSearch", "movieIds": [id] }),
        ))
        .await;
    assert_eq!(command.status, StatusCode::CREATED, "{}", command.body);
    assert_eq!(command.body["name"], "MoviesSearch");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "compat MoviesSearch ran while automation is paused"
    );
    assert_eq!(
        db::settings::get_bool(&lib.app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn post_movie_skips_search_when_search_run_is_scoped_to_another_library() {
    let (lib, _server) = write_lib(&["library:add"]).await;
    let indexer = MockServer::start().await;
    mount_empty_indexer(&indexer).await;
    add_indexer(&lib.app, &indexer).await;

    let default_library = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let other = lib
        .app
        .send(owner_post(
            "/api/v1/libraries",
            &lib.app.owner,
            json!({ "name": "Other" }),
        ))
        .await;
    assert_eq!(other.status, StatusCode::CREATED, "{:?}", other.body);
    let other_library = other.body["id"].as_i64().unwrap() as i32;

    let (user_id, cookie) = scoped_member(
        &lib.app,
        "scoped-search@example.com",
        &["library:add"],
        &[default_library],
    )
    .await;
    add_scoped_role(&lib.app, &user_id, &["search:run"], &[other_library]).await;
    let key = lib
        .app
        .create_key(&cookie, &["library:add", "search:run"])
        .await;

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &key,
            seerr_add_body(&lib, true, true),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !search_reached_indexer(&indexer).await,
        "compat add ran a search with `search:run` scoped to another library"
    );
}

#[tokio::test]
async fn radarr_quality_profile_list_and_movie_writes_only_use_movie_profiles() {
    let (lib, _server) = write_lib(&[
        "library:add",
        "library:edit",
        "library:read",
        "profiles:read",
    ])
    .await;
    let show_profile = db::profiles::list_for_kind(&lib.app.state.db, db::profiles::SHOW)
        .await
        .unwrap()
        .first()
        .expect("seeded show profile")
        .id;

    // The Radarr list holds only movie profiles.
    let listed = lib
        .app
        .send(req("/radarr/api/v3/qualityprofile", &lib.key))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let profiles = listed.body.as_array().unwrap();
    assert!(
        profiles.iter().any(|profile| profile["id"] == lib.profile),
        "{}",
        listed.body
    );
    assert!(
        profiles.iter().all(|profile| profile["id"] != show_profile),
        "{}",
        listed.body
    );

    // Adding a movie with a show profile is a validation error and stores
    // nothing.
    let mut add = seerr_add_body(&lib, true, false);
    add["qualityProfileId"] = json!(show_profile);
    add["profileId"] = json!(show_profile);
    let rejected = lib
        .app
        .send(post_json("/radarr/api/v3/movie", &lib.key, add))
        .await;
    assert_eq!(rejected.status, StatusCode::BAD_REQUEST, "{rejected:?}");
    let errors = rejected.body.as_array().expect("validation array");
    assert_eq!(errors.len(), 1, "{}", rejected.body);
    assert_eq!(errors[0]["propertyName"], "qualityProfileId");
    assert_eq!(errors[0]["severity"], "error");
    assert!(
        errors[0]["errorMessage"]
            .as_str()
            .is_some_and(|message| message.contains("movie quality profile")),
        "{}",
        rejected.body
    );
    assert!(
        db::movies::find_movie_by_tmdb_id(&lib.app.state.db, 603)
            .await
            .unwrap()
            .is_none()
    );

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    // Both single edit forms reject a show profile.
    let via_body = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &lib.key,
            json!({ "id": id, "qualityProfileId": show_profile, "monitored": false }),
        ))
        .await;
    assert_eq!(via_body.status, StatusCode::BAD_REQUEST, "{via_body:?}");
    assert_eq!(via_body.body[0]["propertyName"], "qualityProfileId");

    let via_path = lib
        .app
        .send(put_json(
            &format!("/radarr/api/v3/movie/{id}"),
            &lib.key,
            json!({ "qualityProfileId": show_profile, "monitored": false }),
        ))
        .await;
    assert_eq!(via_path.status, StatusCode::BAD_REQUEST, "{via_path:?}");
    assert_eq!(via_path.body[0]["propertyName"], "qualityProfileId");

    let bulk = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie/editor",
            &lib.key,
            json!({ "movieIds": [id], "qualityProfileId": show_profile }),
        ))
        .await;
    assert_eq!(bulk.status, StatusCode::BAD_REQUEST, "{bulk:?}");
    assert_eq!(bulk.body[0]["propertyName"], "qualityProfileId");

    // The rejected edits changed nothing and attached no show profile.
    let unchanged = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(unchanged.status, StatusCode::OK, "{}", unchanged.body);
    assert_eq!(unchanged.body["monitored"], true);
    assert_eq!(unchanged.body["qualityProfileId"], lib.profile);
    let native = lib
        .app
        .send(native_get(format!("/api/v1/movies/{id}"), &lib.app.owner))
        .await;
    assert_eq!(native.status, StatusCode::OK, "{native:?}");
    assert_eq!(native.body["profiles"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn put_movie_updates_monitored_tags_and_second_profile() {
    let (lib, _server) = write_lib(&["library:add", "library:edit", "library:read"]).await;

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, false, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let tag = tags::ActiveModel {
        label: Set("seerr-tag".to_owned()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();

    let second_profile = seed_profile(&lib.app, "Compat-Write-4K").await;

    // Re-monitor with tags and a new second profile.
    let updated = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &lib.key,
            json!({
                "id": id,
                "tmdbId": 603,
                "qualityProfileId": second_profile,
                "monitored": true,
                "tags": [tag.id],
            }),
        ))
        .await;
    assert_eq!(updated.status, StatusCode::ACCEPTED, "{}", updated.body);
    assert_eq!(updated.body["monitored"], true);
    assert_eq!(updated.body["tags"], json!([tag.id]));
    // The compat view still shows the primary profile only.
    assert_eq!(updated.body["qualityProfileId"], lib.profile);

    // The native view shows both profiles: primary unchanged, second attached
    // as non-primary.
    let native = lib
        .app
        .send(native_get(format!("/api/v1/movies/{id}"), &lib.app.owner))
        .await;
    assert_eq!(native.status, StatusCode::OK, "{native:?}");
    let profiles = native.body["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["qualityProfileId"], lib.profile);
    assert_eq!(profiles[0]["isPrimary"], true);
    assert_eq!(profiles[1]["qualityProfileId"], second_profile);
    assert_eq!(profiles[1]["isPrimary"], false);

    // Upstream `PUT /movie/{id}` form: the path id carries the update, the
    // body may omit `id`, and `moveFiles` is accepted and ignored.
    let by_id = lib
        .app
        .send(put_json(
            &format!("/radarr/api/v3/movie/{id}?moveFiles=true"),
            &lib.key,
            json!({ "monitored": false, "minimumAvailability": "announced" }),
        ))
        .await;
    assert_eq!(by_id.status, StatusCode::ACCEPTED, "{}", by_id.body);
    assert_eq!(by_id.body["id"], id);
    assert_eq!(by_id.body["monitored"], false);
    assert_eq!(by_id.body["minimumAvailability"], "announced");

    // A body id that disagrees with the path is a validation error on `id`
    // and changes nothing.
    let mismatch = lib
        .app
        .send(put_json(
            &format!("/radarr/api/v3/movie/{id}"),
            &lib.key,
            json!({ "id": 99999, "monitored": true }),
        ))
        .await;
    assert_eq!(
        mismatch.status,
        StatusCode::BAD_REQUEST,
        "{}",
        mismatch.body
    );
    assert_eq!(mismatch.body[0]["propertyName"], "id");
    assert_eq!(mismatch.body[0]["attemptedValue"], 99999);
    let unchanged = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(unchanged.status, StatusCode::OK, "{}", unchanged.body);
    assert_eq!(unchanged.body["monitored"], false);

    // Unknown and malformed path ids on the by-id form.
    let missing_by_id = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie/99999",
            &lib.key,
            json!({ "monitored": true }),
        ))
        .await;
    assert_eq!(
        missing_by_id.status,
        StatusCode::NOT_FOUND,
        "{missing_by_id:?}",
    );
    let invalid_by_id = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie/abc",
            &lib.key,
            json!({ "monitored": true }),
        ))
        .await;
    assert_eq!(
        invalid_by_id.status,
        StatusCode::BAD_REQUEST,
        "{}",
        invalid_by_id.body
    );
    assert_eq!(invalid_by_id.body[0]["propertyName"], "id");

    // Unknown id is a compat 404.
    let missing = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &lib.key,
            json!({ "id": 99999, "monitored": true }),
        ))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{missing:?}");
    assert_eq!(missing.body, json!({ "message": "NotFound" }));

    // Without `library:edit` the route is forbidden.
    let cookie = lib
        .app
        .member("editor@example.com", &["library:read"])
        .await;
    let read_key = lib.app.create_key(&cookie, &["library:read"]).await;
    let forbidden = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &read_key,
            json!({ "id": id, "monitored": true }),
        ))
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{forbidden:?}");
    assert_eq!(forbidden.body["requiredPermission"], "library:edit");

    // The by-id form has the same gate.
    let forbidden_by_id = lib
        .app
        .send(put_json(
            &format!("/radarr/api/v3/movie/{id}"),
            &read_key,
            json!({ "monitored": true }),
        ))
        .await;
    assert_eq!(
        forbidden_by_id.status,
        StatusCode::FORBIDDEN,
        "{forbidden_by_id:?}"
    );
    assert_eq!(forbidden_by_id.body["requiredPermission"], "library:edit");

    // Without a key the route is unauthorized.
    let unauth = lib
        .app
        .send(
            Request::put("/radarr/api/v3/movie")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "id": id }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED, "{unauth:?}");
    assert_eq!(unauth.body, json!({ "error": "Unauthorized" }));
}

#[tokio::test]
async fn put_movie_second_profile_attach_needs_library_add() {
    let (lib, _server) = write_lib(&["library:add", "library:edit", "library:read"]).await;

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, false, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let second_profile = seed_profile(&lib.app, "Compat-EditOnly-4K").await;

    // An edit-only key cannot attach a profile it could not add natively: a
    // scoped 404, and the movie is unchanged.
    let cookie = lib
        .app
        .member("editonly@example.com", &["library:edit"])
        .await;
    let edit_key = lib.app.create_key(&cookie, &["library:edit"]).await;
    let denied = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &edit_key,
            json!({ "id": id, "qualityProfileId": second_profile }),
        ))
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND, "{denied:?}");
    assert_eq!(denied.body, json!({ "message": "NotFound" }));
    let native = lib
        .app
        .send(native_get(format!("/api/v1/movies/{id}"), &lib.app.owner))
        .await;
    assert_eq!(native.status, StatusCode::OK, "{native:?}");
    assert_eq!(native.body["monitored"], false);
    assert_eq!(native.body["profiles"].as_array().unwrap().len(), 1);

    // The same key can still touch what it already has: an already-attached
    // profile plus a monitored toggle succeeds.
    let updated = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &edit_key,
            json!({ "id": id, "qualityProfileId": lib.profile, "monitored": true }),
        ))
        .await;
    assert_eq!(updated.status, StatusCode::ACCEPTED, "{}", updated.body);
    assert_eq!(updated.body["monitored"], true);
    let native = lib
        .app
        .send(native_get(format!("/api/v1/movies/{id}"), &lib.app.owner))
        .await;
    assert_eq!(native.status, StatusCode::OK, "{native:?}");
    assert_eq!(native.body["monitored"], true);
    assert_eq!(native.body["profiles"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn delete_movie_with_active_download_is_a_409_and_lists_it() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap() as i32;
    let path = created.body["path"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(format!("{path}/movie.mkv"), b"data").unwrap();
    let download = db::downloads::create(
        &lib.app.state.db,
        db::downloads::NewDownload {
            movie_id: id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "compat-active".into(),
            release_title: "The.Matrix.1999.1080p.BluRay.x264-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let refused = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true&addImportExclusion=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{refused:?}");
    let message = refused.body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("The.Matrix.1999.1080p.BluRay.x264-GRP"),
        "{message}"
    );
    assert!(message.contains("downloading"), "{message}");
    // Nothing changed: the movie, its download row and its folder survive,
    // and the exclusion is not recorded on a refused delete.
    let still = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(still.status, StatusCode::OK, "{still:?}");
    assert!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(std::path::Path::new(&path).join("movie.mkv").exists());
    assert!(
        !db::import_exclusions::is_movie_excluded(&lib.app.state.db, 603)
            .await
            .unwrap()
    );

    db::downloads::mark_removed(&lib.app.state.db, download.id, false, "Removed from queue")
        .await
        .unwrap();
    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{deleted:?}");
    assert!(!std::path::Path::new(&path).exists());
    assert!(
        db::downloads::find(&lib.app.state.db, download.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_movie_respects_delete_files_and_permissions() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;

    // With `deleteFiles=true` the folder goes away; the root folder stays.
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let path = created.body["path"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(format!("{path}/movie.mkv"), b"data").unwrap();

    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true&addImportExclusion=false"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{deleted:?}");
    assert!(!std::path::Path::new(&path).exists());
    assert!(std::path::Path::new(&lib.root_path).exists());
    assert!(
        !db::import_exclusions::is_movie_excluded(&lib.app.state.db, 603)
            .await
            .unwrap(),
        "addImportExclusion=false records nothing"
    );
    let gone = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    // Without `deleteFiles` the folder stays.
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let path = created.body["path"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(&path).unwrap();

    // `addImportExclusion=true` records the exclusion; without
    // `deleteFiles` the folder still stays.
    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?addImportExclusion=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{deleted:?}");
    assert!(std::path::Path::new(&path).exists());
    assert!(
        db::import_exclusions::is_movie_excluded(&lib.app.state.db, 603)
            .await
            .unwrap()
    );

    // Missing movie is a compat 404.
    let missing = lib
        .app
        .send(delete_req("/radarr/api/v3/movie/99999", &lib.key))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{missing:?}");
    assert_eq!(missing.body, json!({ "message": "NotFound" }));

    // Without `library:delete` the route is forbidden.
    let cookie = lib
        .app
        .member("deleter@example.com", &["library:read"])
        .await;
    let read_key = lib.app.create_key(&cookie, &["library:read"]).await;
    let forbidden = lib
        .app
        .send(delete_req(&format!("/radarr/api/v3/movie/{id}"), &read_key))
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN, "{forbidden:?}");
    assert_eq!(forbidden.body["requiredPermission"], "library:delete");

    // Without a key the route is unauthorized.
    let unauth = lib
        .app
        .send(
            Request::delete(format!("/radarr/api/v3/movie/{id}"))
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED, "{unauth:?}");
    assert_eq!(unauth.body, json!({ "error": "Unauthorized" }));
}

#[tokio::test]
async fn delete_movie_keeps_or_removes_a_nested_folder() {
    let (lib, _server) = write_lib(&["library:delete", "library:read"]).await;
    let outer = movies::ActiveModel {
        tmdb_id: Set(911),
        title: Set("Outer".into()),
        sort_title: Set("outer".into()),
        year: Set(2020),
        status: Set("released".into()),
        genres: Set(json!([])),
        root_folder_id: Set(lib.root_id),
        folder_name: Set("Outer (2020)".into()),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let inner = movies::ActiveModel {
        tmdb_id: Set(912),
        title: Set("Inner".into()),
        sort_title: Set("inner".into()),
        year: Set(2021),
        status: Set("released".into()),
        genres: Set(json!([])),
        root_folder_id: Set(lib.root_id),
        folder_name: Set("Outer (2020)/Inner (2021)".into()),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&lib.app.state.db)
    .await
    .unwrap();
    let outer_dir = std::path::Path::new(&lib.root_path).join("Outer (2020)");
    let inner_dir = outer_dir.join("Inner (2021)");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(outer_dir.join("outer.mkv"), b"video").unwrap();
    std::fs::write(inner_dir.join("inner.mkv"), b"video").unwrap();

    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{}?deleteFiles=true", outer.id),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert!(outer_dir.exists());
    assert!(inner_dir.join("inner.mkv").exists());
    assert!(
        db::movies::find(&lib.app.state.db, inner.id)
            .await
            .unwrap()
            .is_some()
    );

    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{}?deleteFiles=true", inner.id),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert!(!inner_dir.exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::movies::find(&lib.app.state.db, inner.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_movie_with_files_discards_an_outside_file_and_checks_its_library() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let movie_path = created.body["path"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(&movie_path).unwrap();
    std::fs::write(format!("{movie_path}/movie.mkv"), b"data").unwrap();

    let other_dir = tempfile::tempdir().unwrap();
    let other_lib = lib
        .app
        .send(owner_post(
            "/api/v1/libraries",
            &lib.app.owner,
            json!({ "name": "Outside-Compat" }),
        ))
        .await;
    assert_eq!(
        other_lib.status,
        StatusCode::CREATED,
        "{:?}",
        other_lib.body
    );
    let other_lib_id = other_lib.body["id"].as_i64().unwrap();
    let other_root = lib
        .app
        .send(owner_post(
            "/api/v1/root-folders",
            &lib.app.owner,
            json!({
                "path": other_dir.path().to_string_lossy(),
                "libraryId": other_lib_id,
            }),
        ))
        .await;
    assert_eq!(
        other_root.status,
        StatusCode::CREATED,
        "{:?}",
        other_root.body
    );
    let folder = other_dir.path().join("The Matrix (1999)");
    std::fs::create_dir_all(&folder).unwrap();
    let outside = folder.join("uhd.mkv");
    std::fs::write(&outside, b"video").unwrap();
    movie_files::ActiveModel {
        movie_id: Set(id as i32),
        relative_path: Set(outside.to_string_lossy().to_string()),
        size: Set(5),
        quality_id: Set(Quality::Bluray1080p.id()),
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
    let (_, cookie) = scoped_member(
        &lib.app,
        "compat-outside@example.com",
        &["library:delete", "library:read"],
        &[default_lib],
    )
    .await;
    let scoped_key = lib
        .app
        .create_key(&cookie, &["library:delete", "library:read"])
        .await;
    let refused = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
            &scoped_key,
        ))
        .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{:?}", refused.body);
    assert_eq!(refused.body, json!({ "message": "NotFound" }));
    assert!(outside.exists(), "the other library's file stays");
    assert!(std::path::Path::new(&movie_path).exists());
    let still = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(still.status, StatusCode::OK, "{:?}", still.body);

    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{:?}", deleted.body);
    assert!(!outside.exists(), "the outside file is discarded");
    assert!(
        !std::path::Path::new(&movie_path).exists(),
        "the movie folder is discarded"
    );
    assert!(!folder.exists(), "the empty outside folder is pruned");
}

#[tokio::test]
async fn delete_movie_refuses_an_empty_root_and_accepts_a_missing_title_folder_with_files() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let path = created.body["path"].as_str().unwrap().to_owned();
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
        let refused = lib
            .app
            .send(delete_req(
                &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
                &lib.key,
            ))
            .await;
        assert_eq!(
            refused.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{:?}",
            refused.body
        );
        let message = refused.body["message"].as_str().unwrap_or_default();
        assert!(message.contains("is empty"), "{message}");
        assert!(message.contains(&lib.root_path), "{message}");
        assert_eq!(
            refused.body.as_object().unwrap().len(),
            1,
            "{:?}",
            refused.body
        );
        let still = lib
            .app
            .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
            .await;
        assert_eq!(still.status, StatusCode::OK, "{:?}", still.body);
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }

    // A mounted root with other content counts the missing title folder as gone.
    std::fs::write(
        std::path::Path::new(&lib.root_path).join("neighbour.mkv"),
        b"keep",
    )
    .unwrap();
    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{:?}", deleted.body);
    assert!(!std::path::Path::new(&path).exists());
    assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
    let gone = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{:?}", gone.body);
}

#[tokio::test]
async fn delete_movie_names_the_root_folder_when_it_is_unavailable() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let bin = tempfile::tempdir().unwrap();
    std::fs::remove_dir_all(&lib.root_path).unwrap();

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
        let failed = lib
            .app
            .send(delete_req(
                &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
                &lib.key,
            ))
            .await;
        assert_eq!(
            failed.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{:?}",
            failed.body
        );
        let message = failed.body["message"].as_str().unwrap_or_default();
        assert!(message.contains("root folder"), "{message}");
        assert!(message.contains(&lib.root_path), "{message}");
        assert_eq!(
            failed.body.as_object().unwrap().len(),
            1,
            "{:?}",
            failed.body
        );
        let still = lib
            .app
            .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
            .await;
        assert_eq!(still.status, StatusCode::OK, "{:?}", still.body);
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn delete_movie_removes_the_library_entry_before_discarding_files() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let path = created.body["path"].as_str().unwrap().to_owned();
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(format!("{path}/movie.mkv"), b"data").unwrap();

    // A recycle bin overlapping the library root makes the folder discard
    // fail. The movie must be gone anyway: the library delete runs first, so
    // a failed request never leaves an entry whose files were destroyed.
    db::settings::set_string(&lib.app.state.db, "recycle_bin.path", &lib.root_path)
        .await
        .unwrap();
    let failed = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?deleteFiles=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(
        failed.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{failed:?}"
    );
    assert!(
        std::path::Path::new(&path).exists(),
        "the failed discard leaves the folder behind"
    );
    let gone = lib
        .app
        .send(req(&format!("/radarr/api/v3/movie/{id}"), &lib.key))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{gone:?}");
}

#[tokio::test]
async fn delete_with_import_exclusion_blocks_readding_until_removed() {
    let (lib, _server) = write_lib(&["library:add", "library:delete", "library:read"]).await;
    let root_folder_id = db::root_folders::list(&lib.app.state.db).await.unwrap()[0].id;

    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let deleted = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{id}?addImportExclusion=true"),
            &lib.key,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{deleted:?}");

    // Compat re-add is a validation array on tmdbId.
    let blocked = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(blocked.status, StatusCode::BAD_REQUEST, "{}", blocked.body);
    let errors = blocked.body.as_array().unwrap();
    assert_eq!(errors[0]["propertyName"], "tmdbId");
    assert_eq!(errors[0]["errorCode"], "ImportExclusionValidator");
    assert_eq!(errors[0]["attemptedValue"], 603);

    // The native add path refuses it too.
    let native_blocked = lib
        .app
        .send(owner_post(
            "/api/v1/movies",
            &lib.app.owner,
            json!({
                "tmdbId": 603,
                "rootFolderId": root_folder_id,
                "qualityProfileIds": [lib.profile],
            }),
        ))
        .await;
    assert_eq!(
        native_blocked.status,
        StatusCode::CONFLICT,
        "{}",
        native_blocked.body
    );
    assert_eq!(native_blocked.body["code"], "movie_excluded");

    // The exclusion is listed natively and removing it unblocks the add.
    let listed = lib
        .app
        .send(native_get(
            "/api/v1/import-exclusions".to_owned(),
            &lib.app.owner,
        ))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let rows = listed.body.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "movie");
    assert_eq!(rows[0]["tmdbId"], 603);
    assert_eq!(rows[0]["title"], "The Matrix");
    let exclusion_id = rows[0]["id"].as_i64().unwrap();

    let removed = lib
        .app
        .send(
            Request::delete(format!("/api/v1/import-exclusions/{exclusion_id}"))
                .header(header::HOST, HOST)
                .header(header::COOKIE, &lib.app.owner)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");

    let recreated = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(recreated.status, StatusCode::CREATED, "{}", recreated.body);
    let id = recreated.body["id"].as_i64().unwrap();

    // The native delete honours the same parameter.
    let native_deleted = lib
        .app
        .send(
            Request::delete(format!("/api/v1/movies/{id}?addImportExclusion=true"))
                .header(header::HOST, HOST)
                .header(header::COOKIE, &lib.app.owner)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(
        native_deleted.status,
        StatusCode::NO_CONTENT,
        "{native_deleted:?}"
    );
    assert!(
        db::import_exclusions::is_movie_excluded(&lib.app.state.db, 603)
            .await
            .unwrap()
    );
    let blocked_again = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &lib.key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(
        blocked_again.status,
        StatusCode::BAD_REQUEST,
        "{}",
        blocked_again.body
    );
}

#[tokio::test]
async fn compat_movie_writes_respect_library_scope() {
    let (lib, _server) = write_lib(&["library:add"]).await;
    let default_lib = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let path_b = dir_b.path().to_str().unwrap().to_owned();

    // Second library B with its own root folder.
    let created_lib = lib
        .app
        .send(owner_post(
            "/api/v1/libraries",
            &lib.app.owner,
            json!({ "name": "Compat-B" }),
        ))
        .await;
    assert_eq!(created_lib.status, StatusCode::CREATED, "{created_lib:?}");
    let lib_b = created_lib.body["id"].as_i64().unwrap() as i32;
    let created_rf = lib
        .app
        .send(owner_post(
            "/api/v1/root-folders",
            &lib.app.owner,
            json!({ "path": path_b, "libraryId": lib_b }),
        ))
        .await;
    assert_eq!(created_rf.status, StatusCode::CREATED, "{created_rf:?}");
    let root_b = created_rf.body["id"].as_i64().unwrap() as i32;

    // A movie living in B, seeded directly (no second TMDB fixture needed).
    let movie_b = db::movies::create(
        &lib.app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 604,
                imdb_id: None,
                title: "Scoped B".to_owned(),
                original_title: None,
                original_language: None,
                sort_title: "scoped b".to_owned(),
                year: 2024,
                overview: None,
                runtime: Some(100),
                status: "released".to_owned(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            root_folder_id: root_b,
            folder_name: "Scoped B (2024)".to_owned(),
            monitored: true,
            minimum_availability: "released".to_owned(),
            collection_id: None,
        },
        &[lib.profile],
        &[],
    )
    .await
    .unwrap();
    let folder_b = std::path::Path::new(&path_b).join("Scoped B (2024)");
    std::fs::create_dir_all(&folder_b).unwrap();

    // Key scoped to the default library only.
    let (_, cookie) = scoped_member(
        &lib.app,
        "scoped@example.com",
        &[
            "library:add",
            "library:edit",
            "library:delete",
            "library:read",
        ],
        &[default_lib],
    )
    .await;
    let scoped_key = lib
        .app
        .create_key(
            &cookie,
            &[
                "library:add",
                "library:edit",
                "library:delete",
                "library:read",
            ],
        )
        .await;

    // POST into B's root folder: scoped 404, nothing created.
    let mut foreign = seerr_add_body(&lib, true, false);
    foreign["tmdbId"] = json!(605);
    foreign["rootFolderPath"] = json!(&path_b);
    let post_b = lib
        .app
        .send(post_json("/radarr/api/v3/movie", &scoped_key, foreign))
        .await;
    assert_eq!(post_b.status, StatusCode::NOT_FOUND, "{post_b:?}");
    assert_eq!(post_b.body, json!({ "message": "NotFound" }));
    assert!(
        db::movies::find_movie_by_tmdb_id(&lib.app.state.db, 605)
            .await
            .unwrap()
            .is_none()
    );

    // PUT and DELETE against B's movie: scoped 404, movie and folder intact.
    let put_b = lib
        .app
        .send(put_json(
            "/radarr/api/v3/movie",
            &scoped_key,
            json!({ "id": movie_b.model.id, "monitored": false }),
        ))
        .await;
    assert_eq!(put_b.status, StatusCode::NOT_FOUND, "{put_b:?}");
    assert!(
        db::movies::find(&lib.app.state.db, movie_b.model.id)
            .await
            .unwrap()
            .unwrap()
            .model
            .monitored
    );
    let delete_b = lib
        .app
        .send(delete_req(
            &format!("/radarr/api/v3/movie/{}?deleteFiles=true", movie_b.model.id),
            &scoped_key,
        ))
        .await;
    assert_eq!(delete_b.status, StatusCode::NOT_FOUND, "{delete_b:?}");
    assert!(
        db::movies::find(&lib.app.state.db, movie_b.model.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(folder_b.exists());

    // Control: the same key adds into its own library.
    let created = lib
        .app
        .send(post_json(
            "/radarr/api/v3/movie",
            &scoped_key,
            seerr_add_body(&lib, true, false),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
}
