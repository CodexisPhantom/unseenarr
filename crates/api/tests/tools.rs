//! Tool catalog and its in-process API executor (ADR 0015).

use std::collections::BTreeSet;

use api::access::{Access, Caller};
use api::tools::{ApiToolExecutor, backing_routes, catalog_for};
use api::{AppState, routes};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{
    media_requests, movies, role_permissions, roles, root_folders, shows, user_roles,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tools::{ToolError, ToolExecutor};
use unseenarr_core::permission::{EffectivePermissions, LibraryScope, Permission};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn state() -> (AppState, TempDir) {
    let (db, dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    (state, dir)
}

fn caller(permissions: &[&str]) -> Caller {
    Caller::new(
        "user-1",
        EffectivePermissions::new(false, permissions.iter().copied()),
        None,
        None,
    )
}

async fn seed_movie_in_library(
    state: &AppState,
    library_id: i32,
    tmdb_id: i32,
    title: &str,
    sort_title: &str,
    root_path: &str,
) -> i32 {
    let root = root_folders::ActiveModel {
        path: Set(root_path.into()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let movie = movies::ActiveModel {
        tmdb_id: Set(tmdb_id),
        title: Set(title.into()),
        sort_title: Set(sort_title.into()),
        year: Set(1999),
        status: Set("released".into()),
        genres: Set(json!([])),
        root_folder_id: Set(root.id),
        folder_name: Set(format!("{title} (1999)")),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    movie.id
}

async fn seed_movie(state: &AppState) -> i32 {
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    seed_movie_in_library(
        state,
        library_id,
        603,
        "The Matrix",
        "matrix",
        "/movies-tools-test",
    )
    .await
}

async fn seed_movie_with_profile(
    state: &AppState,
    tmdb_id: i32,
    title: &str,
    root_folder_id: i32,
) -> (i32, i32) {
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("default movie profile");
    let created = db::movies::create(
        &state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id,
                imdb_id: None,
                title: title.into(),
                original_title: None,
                original_language: None,
                sort_title: title.to_lowercase(),
                year: 1999,
                overview: None,
                runtime: None,
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id,
            folder_name: format!("{title} (1999)"),
            monitored: true,
            minimum_availability: "released".into(),
        },
        &[profile.id],
        &[],
    )
    .await
    .unwrap();
    (
        created.model.id,
        created
            .profiles
            .first()
            .map(|profile| profile.id)
            .expect("primary profile"),
    )
}

async fn seed_movie_root(state: &AppState, path: &str) -> i32 {
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    root_folders::ActiveModel {
        path: Set(path.into()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap()
    .id
}

async fn mount_qbittorrent(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "unseenarr": { "name": "unseenarr", "savePath": "/downloads" },
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains("unseenarr"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_caller_without_the_permission_cannot_see_or_run_movie_tools() {
    let (state, _dir) = state().await;
    let denied = caller(&["queue:read"]);
    let names: Vec<&str> = catalog_for(&denied).iter().map(|tool| tool.name).collect();
    assert!(!names.contains(&"list_movies"));
    assert!(!names.contains(&"get_movie"));
    assert!(names.contains(&"get_health"));

    let executor = ApiToolExecutor::new(state);
    assert_eq!(
        executor.execute("list_movies", json!({}), &denied).await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute("get_movie", json!({ "id": 1 }), &denied)
            .await,
        Err(ToolError::Forbidden)
    );

    let reader = caller(&["library:read"]);
    let names: Vec<&str> = catalog_for(&reader).iter().map(|tool| tool.name).collect();
    assert!(names.contains(&"list_movies"));
    assert!(names.contains(&"get_movie"));
    assert!(names.contains(&"get_health"));
}

#[tokio::test]
async fn an_api_key_without_library_read_cannot_see_or_run_movie_tools() {
    let (state, _dir) = state().await;
    db::testing::insert_user(&state.db, "user-1").await;
    let role = roles::ActiveModel {
        name: Set("Tools role".into()),
        is_owner: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    for permission in ["library:read", "queue:read"] {
        role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set(permission.into()),
        }
        .insert(&state.db)
        .await
        .unwrap();
    }
    user_roles::ActiveModel {
        user_id: Set("user-1".into()),
        role_id: Set(role.id),
        all_libraries: Set(true),
    }
    .insert(&state.db)
    .await
    .unwrap();

    let key = "tools-test-api-key";
    let hash: String = Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let key_permissions = BTreeSet::from(["queue:read".to_owned()]);
    db::api_keys::create(
        &state.db,
        "user-1",
        "Tools",
        &hash,
        &key[..8],
        &key_permissions,
    )
    .await
    .unwrap();

    let resolved = api::access::caller_from_api_key(&state, key)
        .await
        .expect("key resolves");
    assert!(resolved.has(Permission::QueueRead));
    assert!(!resolved.has(Permission::LibraryRead));

    let names: Vec<&str> = catalog_for(&resolved)
        .iter()
        .map(|tool| tool.name)
        .collect();
    assert!(!names.contains(&"list_movies"));
    assert!(!names.contains(&"get_movie"));
    assert!(names.contains(&"get_health"));

    let executor = ApiToolExecutor::new(state);
    assert_eq!(
        executor.execute("list_movies", json!({}), &resolved).await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute("get_movie", json!({ "id": 1 }), &resolved)
            .await,
        Err(ToolError::Forbidden)
    );
}

#[test]
fn every_tool_matches_its_backing_route_and_permission() {
    let api_routes = routes();
    let entries = api_routes.entries();
    for tool in tools::catalog().tools() {
        let routes = backing_routes(tool.name);
        assert!(
            !routes.is_empty(),
            "tool `{}` has no backing route",
            tool.name
        );
        for (method, path) in routes {
            let entry = entries
                .iter()
                .find(|entry| entry.method == method && entry.path == path)
                .unwrap_or_else(|| panic!("no route {method} {path} for tool {}", tool.name));
            let route_permission = match entry.access {
                Some(Access::Permission(permission)) => Some(permission),
                Some(Access::Public) => None,
                Some(Access::Authenticated) => panic!(
                    "route {method} {path} is authenticated without a permission, so tool {} cannot declare None",
                    tool.name
                ),
                None => panic!("route {method} {path} has no access declaration"),
            };
            assert_eq!(
                tool.permission, route_permission,
                "tool {} and route {method} {path} disagree",
                tool.name
            );
        }
    }
}

#[tokio::test]
async fn read_tools_return_movies_and_health() {
    let (state, _dir) = state().await;
    let id = seed_movie(&state).await;
    let executor = ApiToolExecutor::new(state);
    let reader = caller(&["library:read"]);

    let list = executor
        .execute("list_movies", json!({}), &reader)
        .await
        .unwrap();
    let list = list.as_array().expect("movie array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], id);
    assert_eq!(list[0]["title"], "The Matrix");

    let movie = executor
        .execute("get_movie", json!({ "id": id }), &reader)
        .await
        .unwrap();
    assert_eq!(movie["id"], id);
    assert_eq!(movie["title"], "The Matrix");

    let health = executor
        .execute("get_health", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["database"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));

    assert_eq!(
        executor
            .execute("get_movie", json!({ "id": id + 1000 }), &reader)
            .await,
        Err(ToolError::NotFound)
    );
    assert!(matches!(
        executor.execute("get_movie", json!({}), &reader).await,
        Err(ToolError::InvalidArguments(_))
    ));
}

#[tokio::test]
async fn a_library_scoped_caller_only_sees_its_library() {
    let (state, _dir) = state().await;
    let first_library = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let second_library = db::libraries::create(&state.db, "Second".into())
        .await
        .unwrap()
        .library
        .id;
    let first_movie = seed_movie_in_library(
        &state,
        first_library,
        603,
        "The Matrix",
        "matrix",
        "/movies-first-library",
    )
    .await;
    let second_movie = seed_movie_in_library(
        &state,
        second_library,
        604,
        "The Matrix Reloaded",
        "matrix reloaded",
        "/movies-second-library",
    )
    .await;

    let scoped = EffectivePermissions::from_scoped(
        false,
        [(
            "library:read",
            LibraryScope::Libraries(BTreeSet::from([first_library])),
        )],
    );
    let scoped = Caller::new("user-1", scoped, None, None);
    let executor = ApiToolExecutor::new(state);

    let list = executor
        .execute("list_movies", json!({}), &scoped)
        .await
        .unwrap();
    let list = list.as_array().expect("movie array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], first_movie);

    let movie = executor
        .execute("get_movie", json!({ "id": first_movie }), &scoped)
        .await
        .unwrap();
    assert_eq!(movie["id"], first_movie);

    assert_eq!(
        executor
            .execute("get_movie", json!({ "id": second_movie }), &scoped)
            .await,
        Err(ToolError::NotFound)
    );
}

#[tokio::test]
async fn execute_rejects_unknown_tools_and_bad_arguments() {
    let (state, _dir) = state().await;
    let executor = ApiToolExecutor::new(state);
    let reader = caller(&["library:read"]);

    assert_eq!(
        executor.execute("no_such_tool", json!({}), &reader).await,
        Err(ToolError::UnknownTool("no_such_tool".into()))
    );
    assert!(matches!(
        executor
            .execute("get_movie", json!({ "id": 1, "extra": true }), &reader)
            .await,
        Err(ToolError::InvalidArguments(_))
    ));
    assert!(matches!(
        executor
            .execute("get_movie", json!({ "id": "not-a-number" }), &reader)
            .await,
        Err(ToolError::InvalidArguments(_))
    ));
    assert!(matches!(
        executor
            .execute("list_movies", json!({ "extra": true }), &reader)
            .await,
        Err(ToolError::InvalidArguments(_))
    ));
}

#[tokio::test]
async fn get_health_returns_the_degraded_report() {
    let (state, _dir) = state().await;
    state.db.clone().close().await.unwrap();
    let executor = ApiToolExecutor::new(state);
    let health = executor
        .execute("get_health", json!({}), &caller(&[]))
        .await
        .unwrap();
    assert_eq!(health["status"], "error");
    assert_eq!(health["database"], "error");
    assert!(health["databaseLatencyMs"].is_null());
}

#[tokio::test]
async fn remaining_read_tools_return_data_and_respect_permissions() {
    let (state, _dir) = state().await;
    let movie_id = seed_movie(&state).await;
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let show_root = root_folders::ActiveModel {
        path: Set("/shows-tools-test".into()),
        media_kind: Set("show".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(8001)),
        tmdb_id: Set(Some(1001)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Test Show".into()),
        sort_title: Set("test show".into()),
        year: Set(2024),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(show_root.id),
        folder_name: Set("Test Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let indexer = db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: "Test Indexer".into(),
            kind: "torznab".into(),
            url: "http://indexer.test/api".into(),
            api_key: String::new(),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            use_proxy: false,
            enabled: true,
            minimum_delay_seconds: 0,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let format = db::custom_formats::create(
        &state.db,
        db::custom_formats::Values {
            name: "HDR".into(),
            media_kind: "movie".into(),
            include_when_renaming: false,
            specifications: json!([]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("default profile");
    db::history::record_grabbed(
        &state.db,
        movie_id,
        "{\"releaseTitle\":\"Test Release\"}".into(),
    )
    .await
    .unwrap();
    db::testing::insert_user(&state.db, "user-1").await;
    let request = media_requests::ActiveModel {
        target_kind: Set("movie".into()),
        tmdb_id: Set(Some(999)),
        title: Set("Requested Movie".into()),
        library_id: Set(library_id),
        requester_id: Set(Some("user-1".into())),
        requester_name: Set("user-1".into()),
        state: Set("pending".into()),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();

    let executor = ApiToolExecutor::new(state);
    let reader = caller(&[
        "library:read",
        "queue:read",
        "indexers:read",
        "profiles:read",
        "requests:approve",
        "requests:create",
    ]);

    let shows = executor
        .execute("list_shows", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(shows[0]["id"], show.id);
    assert_eq!(shows[0]["title"], "Test Show");
    let one_show = executor
        .execute("get_show", json!({ "id": show.id }), &reader)
        .await
        .unwrap();
    assert_eq!(one_show["title"], "Test Show");

    assert_eq!(
        executor
            .execute("list_queue", json!({}), &reader)
            .await
            .unwrap(),
        json!([])
    );
    let history = executor
        .execute(
            "list_history",
            json!({ "movieId": movie_id, "event": "grabbed" }),
            &reader,
        )
        .await
        .unwrap();
    assert_eq!(history["total"], 1);
    assert_eq!(history["items"][0]["movieId"], movie_id);
    assert_eq!(history["items"][0]["event"], "grabbed");

    let indexers = executor
        .execute("list_indexers", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(indexers[0]["id"], indexer.model.id);
    let one_indexer = executor
        .execute("get_indexer", json!({ "id": indexer.model.id }), &reader)
        .await
        .unwrap();
    assert_eq!(one_indexer["name"], "Test Indexer");

    let requests = executor
        .execute("list_requests", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(requests[0]["id"], request.id);
    let mine = executor
        .execute("list_my_requests", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(mine[0]["id"], request.id);

    let language_profiles = executor
        .execute("list_language_profiles", json!({}), &reader)
        .await
        .unwrap();
    assert!(language_profiles.is_array());
    let movie_subtitles = executor
        .execute("list_movie_subtitles", json!({ "id": movie_id }), &reader)
        .await
        .unwrap();
    assert!(movie_subtitles["subtitles"].is_array());
    let show_subtitles = executor
        .execute("list_show_subtitles", json!({ "id": show.id }), &reader)
        .await
        .unwrap();
    assert!(show_subtitles["subtitles"].is_array());

    let profiles = executor
        .execute("list_quality_profiles", json!({}), &reader)
        .await
        .unwrap();
    assert!(profiles.as_array().is_some_and(|items| !items.is_empty()));
    let one_profile = executor
        .execute("get_quality_profile", json!({ "id": profile.id }), &reader)
        .await
        .unwrap();
    assert_eq!(one_profile["id"], profile.id);
    let formats = executor
        .execute("list_custom_formats", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(formats[0]["id"], format.id);
    let one_format = executor
        .execute("get_custom_format", json!({ "id": format.id }), &reader)
        .await
        .unwrap();
    assert_eq!(one_format["name"], "HDR");
    let definitions = executor
        .execute(
            "list_quality_definitions",
            json!({ "mediaKind": "movie" }),
            &reader,
        )
        .await
        .unwrap();
    assert!(
        definitions
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );

    let library_only = caller(&["library:read"]);
    for (name, args) in [
        ("list_queue", json!({})),
        ("list_history", json!({})),
        ("list_indexers", json!({})),
        ("get_indexer", json!({ "id": indexer.model.id })),
        ("list_requests", json!({})),
        ("list_my_requests", json!({})),
        ("list_quality_profiles", json!({})),
        ("get_quality_profile", json!({ "id": profile.id })),
        ("list_custom_formats", json!({})),
        ("get_custom_format", json!({ "id": format.id })),
        ("list_quality_definitions", json!({})),
    ] {
        assert_eq!(
            executor.execute(name, args, &library_only).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
    let without_library = caller(&["queue:read"]);
    for (name, args) in [
        ("list_shows", json!({})),
        ("get_show", json!({ "id": show.id })),
        ("list_language_profiles", json!({})),
        ("list_movie_subtitles", json!({ "id": movie_id })),
        ("list_show_subtitles", json!({ "id": show.id })),
    ] {
        assert_eq!(
            executor.execute(name, args, &without_library).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
}

#[tokio::test]
async fn mutating_tools_run_through_their_backing_routes() {
    let (state, _dir) = state().await;
    let movie_id = seed_movie(&state).await;
    let executor = ApiToolExecutor::new(state);
    let editor = caller(&["library:edit"]);

    let updated = executor
        .execute(
            "set_monitored",
            json!({ "target": "movie", "id": movie_id, "monitored": false }),
            &editor,
        )
        .await
        .unwrap();
    assert_eq!(updated["id"], movie_id);
    assert_eq!(updated["monitored"], false);
    assert!(matches!(
        executor
            .execute(
                "set_monitored",
                json!({ "target": "movie", "id": movie_id }),
                &editor
            )
            .await,
        Err(ToolError::InvalidArguments(_))
    ));

    let grabber = caller(&["release:grab"]);
    assert_eq!(
        executor
            .execute("grab_release", json!({ "id": "missing" }), &grabber)
            .await,
        Err(ToolError::NotFound)
    );
    let manager = caller(&["queue:manage"]);
    for (name, args) in [
        ("remove_queue_item", json!({ "id": 999 })),
        ("retry_queue_item", json!({ "id": 999 })),
        (
            "match_queue_item",
            json!({ "id": 999, "movieId": movie_id }),
        ),
    ] {
        assert_eq!(
            executor.execute(name, args, &manager).await,
            Err(ToolError::NotFound),
            "{name}"
        );
    }
    let adder = caller(&["library:add"]);
    assert!(matches!(
        executor.execute("add_movie", json!({}), &adder).await,
        Err(ToolError::InvalidArguments(_))
    ));
}

const TMDB_MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const GRAB_HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";

#[tokio::test]
async fn add_movie_runs_through_its_backing_route() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(TMDB_MOVIE.as_bytes().to_vec(), "application/json"),
        )
        .mount(&server)
        .await;
    let (mut state, dir) = state().await;
    state.tmdb_base_url = server.uri();
    db::settings::set_secret(
        &state.db,
        &state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new("fixture-key-0123456789abcdef"),
    )
    .await
    .unwrap();
    let root_path = dir.path().join("movies");
    std::fs::create_dir_all(&root_path).unwrap();
    let root_id = seed_movie_root(&state, &root_path.to_string_lossy()).await;
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("default movie profile");
    let executor = ApiToolExecutor::new(state);
    let adder = caller(&["library:add"]);

    let added = executor
        .execute(
            "add_movie",
            json!({
                "tmdbId": 603,
                "rootFolderId": root_id,
                "qualityProfileIds": [profile.id],
            }),
            &adder,
        )
        .await
        .unwrap();
    assert_eq!(added["tmdbId"], 603);
    assert_eq!(added["title"], "The Matrix");
    assert_eq!(added["monitored"], true);
    assert_eq!(added["minimumAvailability"], "released");
}

#[tokio::test]
async fn grab_release_runs_through_its_backing_route() {
    let server = MockServer::start().await;
    mount_qbittorrent(&server).await;
    let (state, _dir) = state().await;
    let root_id = seed_movie_root(&state, "/movies-grab-tools").await;
    let (movie_id, movie_profile_id) =
        seed_movie_with_profile(&state, 603, "The Matrix", root_id).await;
    db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "qBit".into(),
            kind: "qbittorrent".into(),
            url: server.uri(),
            username: Some("admin".into()),
            password: Some(db::secret::encrypt(
                &state.secrets,
                &db::secret::Secret::new("pw"),
            )),
            api_key: None,
            category: "unseenarr".into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    state.search_cache.insert(
        "rel1".into(),
        CachedRelease {
            target: CachedTarget::Movie {
                movie_id,
                movie_profile_id,
            },
            indexer_id: 1,
            indexer_name: "Test Indexer".into(),
            guid: "guid:matrix".into(),
            title: "The.Matrix.1999.1080p.BluRay".into(),
            indexer_flags: Vec::new(),
            download_url: None,
            magnet_url: Some(format!("magnet:?xt=urn:btih:{GRAB_HASH}&dn=matrix")),
            info_hash: Some(GRAB_HASH.into()),
            size: Some(4_000_000_000),
            quality_id: 7,
            custom_format_score: 0,
            protocol: "torrent".into(),
            accepted: true,
        },
    );
    let executor = ApiToolExecutor::new(state);
    let grabber = caller(&["release:grab"]);

    let grabbed = executor
        .execute("grab_release", json!({ "id": "rel1" }), &grabber)
        .await
        .unwrap();
    assert_eq!(grabbed["clientDownloadId"], GRAB_HASH);
    assert!(grabbed["downloadId"].as_i64().is_some());
}

#[tokio::test]
async fn queue_tools_run_through_their_backing_routes() {
    let (state, _dir) = state().await;
    let movie_id = seed_movie(&state).await;
    let root_id = seed_movie_root(&state, "/movies-match-tools").await;
    let (wrong_movie, wrong_profile) =
        seed_movie_with_profile(&state, 1603, "Wrong Movie", root_id).await;
    let (right_movie, _) = seed_movie_with_profile(&state, 1604, "Right Movie", root_id).await;

    let remove = db::downloads::create(
        &state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "remove-tools".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let retry = db::downloads::create(
        &state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: "retry-tools".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();
    let matched = db::downloads::create(
        &state.db,
        db::downloads::NewDownload {
            movie_id: wrong_movie,
            movie_profile_id: Some(wrong_profile),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "match-tools".into(),
            release_title: "Wrong.Movie.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1,
            state: "importFailed".into(),
        },
    )
    .await
    .unwrap();

    let db = state.db.clone();
    let executor = ApiToolExecutor::new(state);
    let manager = caller(&["queue:manage"]);

    let removed = executor
        .execute(
            "remove_queue_item",
            json!({ "id": remove.id, "removeFromClient": false }),
            &manager,
        )
        .await
        .unwrap();
    assert_eq!(removed, Value::Null);
    let after_remove = db::downloads::find(&db, remove.id).await.unwrap().unwrap();
    assert_eq!(after_remove.state, "removed");

    let retried = executor
        .execute("retry_queue_item", json!({ "id": retry.id }), &manager)
        .await
        .unwrap();
    assert_eq!(retried["id"], retry.id);
    assert_eq!(retried["state"], "importFailed");

    let matched_reply = executor
        .execute(
            "match_queue_item",
            json!({ "id": matched.id, "movieId": right_movie }),
            &manager,
        )
        .await
        .unwrap();
    assert_eq!(matched_reply["id"], matched.id);
    let after_match = db::downloads::find(&db, matched.id).await.unwrap().unwrap();
    assert_eq!(after_match.movie_id, Some(right_movie));
}

#[tokio::test]
async fn request_media_runs_through_its_backing_route() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(TMDB_MOVIE.as_bytes().to_vec(), "application/json"),
        )
        .mount(&server)
        .await;
    let (mut state, dir) = state().await;
    state.tmdb_base_url = server.uri();
    db::testing::insert_user(&state.db, "user-1").await;
    db::settings::set_secret(
        &state.db,
        &state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new("fixture-key-0123456789abcdef"),
    )
    .await
    .unwrap();
    let root_path = dir.path().join("request-movies");
    std::fs::create_dir_all(&root_path).unwrap();
    let root_id = seed_movie_root(&state, &root_path.to_string_lossy()).await;
    let executor = ApiToolExecutor::new(state);
    let requester = caller(&["requests:create"]);

    let created = executor
        .execute(
            "request_media",
            json!({
                "targetKind": "movie",
                "tmdbId": 603,
                "rootFolderId": root_id,
                "message": "Please add this"
            }),
            &requester,
        )
        .await
        .unwrap();
    assert_eq!(created["targetKind"], "movie");
    assert_eq!(created["tmdbId"], 603);
    assert_eq!(created["title"], "The Matrix");
    assert_eq!(created["state"], "pending");
    assert!(created["id"].as_i64().is_some());
}

#[tokio::test]
async fn destructive_tools_run_through_their_backing_routes() {
    let (state, dir) = state().await;
    let root_path = dir.path().join("delete-library-root");
    std::fs::create_dir_all(&root_path).unwrap();
    let root_id = seed_movie_root(&state, &root_path.to_string_lossy()).await;
    let (movie_id, _) = seed_movie_with_profile(&state, 603, "The Matrix", root_id).await;
    let movie_dir = root_path.join("The Matrix (1999)");
    std::fs::create_dir_all(&movie_dir).unwrap();
    let file_path = movie_dir.join("matrix.mkv");
    std::fs::write(&file_path, b"video").unwrap();
    let file_ids = db::movies::adopt_files(
        &state.db,
        movie_id,
        &[db::movies::NewFile {
            relative_path: "matrix.mkv".into(),
            size: 5,
            quality_id: 7,
            languages: Vec::new(),
            scene_name: None,
            release_group: None,
            edition: None,
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    let file_id = file_ids[0];

    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let show_root = root_folders::ActiveModel {
        path: Set("/shows-tools-delete".into()),
        media_kind: Set("show".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show_id = shows::ActiveModel {
        tvdb_id: Set(Some(9001)),
        tmdb_id: Set(Some(2001)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Delete Show".into()),
        sort_title: Set("delete show".into()),
        year: Set(2024),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(show_root.id),
        folder_name: Set("Delete Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap()
    .id;
    let db = state.db.clone();
    let executor = ApiToolExecutor::new(state);
    let deleter = caller(&["library:delete"]);

    let deleted_file = executor
        .execute(
            "delete_file",
            json!({ "movieId": movie_id, "fileId": file_id }),
            &deleter,
        )
        .await
        .unwrap();
    assert_eq!(deleted_file, Value::Null);
    assert!(!file_path.exists());
    assert!(
        db::movies::files_of(&db, movie_id)
            .await
            .unwrap()
            .is_empty()
    );

    let deleted_show = executor
        .execute("delete_show", json!({ "id": show_id }), &deleter)
        .await
        .unwrap();
    assert_eq!(deleted_show, Value::Null);
    assert!(db::shows::find(&db, show_id).await.unwrap().is_none());

    let deleted_movie = executor
        .execute("delete_movie", json!({ "id": movie_id }), &deleter)
        .await
        .unwrap();
    assert_eq!(deleted_movie, Value::Null);
    assert!(db::movies::find(&db, movie_id).await.unwrap().is_none());
}
