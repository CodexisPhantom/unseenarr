//! Tool catalog and its in-process API executor (ADR 0015).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use api::access::{Access, Caller};
use api::scheduler::{Interval, Scheduler, Task};
use api::tools::{ApiToolExecutor, backing_routes, catalog_for, validate_arguments};
use api::{AppState, routes};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{
    blocklist, collections, episodes, media_requests, movie_files, movies, role_permissions, roles,
    root_folders, seasons, shows, user_roles,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tools::{ToolError, ToolExecutor, effective_arguments};
use unseenarr_core::permission::{EffectivePermissions, LibraryScope, Permission};
use unseenarr_core::quality::Quality;
use unseenarr_core::search::{CachedRelease, CachedTarget};
use wiremock::matchers::{body_json, body_string_contains, method, path, query_param};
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
                digital_release: Some("1999-03-31".into()),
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

async fn seed_tool_indexer(state: &AppState, url: &str) -> i32 {
    db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: format!("Tool indexer {url}"),
            kind: "torznab".into(),
            url: url.to_owned(),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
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
            tags: Vec::new(),
        },
    )
    .await
    .unwrap()
    .model
    .id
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
async fn new_library_tools_respect_library_scope() {
    let (state, _dir) = state().await;
    db::testing::insert_user(&state.db, "user-1").await;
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
        "First Movie",
        "first movie",
        "/movies-scope-first",
    )
    .await;
    let second_movie = seed_movie_in_library(
        &state,
        second_library,
        604,
        "Second Movie",
        "second movie",
        "/movies-scope-second",
    )
    .await;
    let (first_show, _) =
        seed_show_in_library_with_episode(&state, first_library, 1001, "First Show").await;
    let (second_show, second_episode) =
        seed_show_in_library_with_episode(&state, second_library, 1002, "Second Show").await;
    let second_root = db::movies::find(&state.db, second_movie)
        .await
        .unwrap()
        .unwrap()
        .model
        .root_folder_id;
    let first_block = blocklist::ActiveModel {
        movie_id: Set(Some(first_movie)),
        show_id: Set(None),
        release_title: Set("Bad.First".into()),
        release_title_normalized: Set("bad first".into()),
        indexer_id: Set(None),
        reason: Set("failed".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let second_block = blocklist::ActiveModel {
        movie_id: Set(Some(second_movie)),
        show_id: Set(None),
        release_title: Set("Bad.Second".into()),
        release_title_normalized: Set("bad second".into()),
        indexer_id: Set(None),
        reason: Set("failed".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("movie profile");
    let second_request = media_requests::ActiveModel {
        target_kind: Set("movie".into()),
        tmdb_id: Set(Some(604)),
        title: Set("Second Movie".into()),
        library_id: Set(second_library),
        root_folder_id: Set(Some(second_root)),
        quality_profile_id: Set(Some(profile.id)),
        requester_id: Set(Some("user-1".into())),
        requester_name: Set("User".into()),
        state: Set("pending".into()),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let second_collection = collections::ActiveModel {
        tmdb_id: Set(2344),
        title: Set("Second Collection".into()),
        sort_title: Set("second collection".into()),
        monitored: Set(false),
        minimum_availability: Set("released".into()),
        root_folder_id: Set(Some(second_root)),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let permissions = [
        "library:read",
        "library:edit",
        "library:add",
        "queue:manage",
        "requests:approve",
        "subtitles:manage",
        "settings:read",
    ];
    let scoped = Caller::new(
        "user-1",
        EffectivePermissions::from_scoped(
            false,
            permissions.into_iter().map(|permission| {
                (
                    permission,
                    LibraryScope::Libraries(BTreeSet::from([first_library])),
                )
            }),
        ),
        None,
        None,
    );
    let executor = ApiToolExecutor::new(state);

    for (tool, args) in [
        ("approve_request", json!({ "id": second_request.id })),
        ("deny_request", json!({ "id": second_request.id })),
    ] {
        assert_eq!(
            executor.execute(tool, args, &scoped).await,
            Err(ToolError::NotFound),
            "{tool}"
        );
    }
    let blocklist = executor
        .execute("list_blocklist", json!({}), &scoped)
        .await
        .unwrap();
    let items = blocklist.as_array().unwrap();
    assert_eq!(items.len(), 1, "{blocklist}");
    assert_eq!(items[0]["id"], first_block.id);
    assert_eq!(
        executor
            .execute(
                "remove_blocklist_item",
                json!({ "id": second_block.id }),
                &scoped
            )
            .await,
        Err(ToolError::NotFound)
    );
    for (tool, args) in [
        (
            "set_monitored",
            json!({ "target": "movie", "id": second_movie, "monitored": false }),
        ),
        (
            "set_monitored",
            json!({ "target": "show", "id": second_show, "monitored": false }),
        ),
        (
            "set_season_monitored",
            json!({ "showId": second_show, "seasonNumber": 1, "monitored": false }),
        ),
        (
            "set_episode_monitored",
            json!({ "showId": second_show, "episodeId": second_episode, "monitored": false }),
        ),
        (
            "update_collection",
            json!({ "id": second_collection.id, "monitored": false }),
        ),
        ("scan_movie_subtitles", json!({ "id": second_movie })),
        ("scan_show_subtitles", json!({ "id": second_show })),
        (
            "search_movie_subtitles",
            json!({ "movieId": second_movie, "fileId": 1 }),
        ),
        (
            "search_episode_subtitles",
            json!({ "showId": second_show, "fileId": 1 }),
        ),
    ] {
        assert_eq!(
            executor.execute(tool, args, &scoped).await,
            Err(ToolError::NotFound),
            "{tool}"
        );
    }
    let collections = executor
        .execute("list_collections", json!({}), &scoped)
        .await
        .unwrap();
    assert!(
        collections
            .as_array()
            .unwrap()
            .iter()
            .all(|collection| collection["id"] != second_collection.id),
        "{collections}"
    );
    let libraries = executor
        .execute("list_libraries", json!({}), &scoped)
        .await
        .unwrap();
    let libraries = libraries.as_array().unwrap();
    assert_eq!(libraries.len(), 1, "{libraries:?}");
    assert_eq!(libraries[0]["id"], first_library);
    // The in-scope title and show stay usable.
    assert!(
        executor
            .execute(
                "set_monitored",
                json!({ "target": "movie", "id": first_movie, "monitored": false }),
                &scoped
            )
            .await
            .is_ok()
    );
    assert!(
        executor
            .execute(
                "set_season_monitored",
                json!({ "showId": first_show, "seasonNumber": 1, "monitored": true }),
                &scoped
            )
            .await
            .is_ok()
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
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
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
const TMDB_SEARCH: &str = include_str!("../../../fixtures/tmdb/search_movie.json");
const TMDB_TV: &str = include_str!("../../../fixtures/tmdb/tv_1001.json");
const TMDB_TV_SEARCH: &str = include_str!("../../../fixtures/tmdb/tv_search.json");
const TMDB_TV_S1: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_1.json");
const TMDB_TV_S2: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_2.json");
const GRAB_HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const OS_SEARCH: &str = include_str!("../../../fixtures/opensubtitles/search.json");
const OS_LOGIN: &str = include_str!("../../../fixtures/opensubtitles/login.json");
const OS_DOWNLOAD: &str = include_str!("../../../fixtures/opensubtitles/download.json");
const OS_SUBTITLE_FILE: &[u8] = include_bytes!("../../../fixtures/opensubtitles/subtitle.srt");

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
            minimum_ratio: None,
            minimum_seed_time_seconds: None,
            download_url: None,
            magnet_url: Some(format!("magnet:?xt=urn:btih:{GRAB_HASH}&dn=matrix")),
            info_hash: Some(GRAB_HASH.into()),
            size: Some(4_000_000_000),
            quality_id: 7,
            custom_format_score: 0,
            protocol: "torrent".into(),
            accepted: true,
            group: Vec::new(),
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
async fn search_and_grab_tools_work_with_grouped_release_sources() {
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    for (server, guid) in [(&first, "guid-first"), (&second, "guid-second")] {
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(xml_response(GROUPED_SEARCH_CAPS))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("t", "movie"))
            .and(query_param("limit", "1"))
            .respond_with(xml_response(&grouped_release_feed(guid)))
            .expect(1)
            .mount(server)
            .await;
    }
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent).await;
    let (state, _dir) = state().await;
    let root_id = seed_movie_root(&state, "/movies-grouped-tools").await;
    let (movie_id, _) = seed_movie_with_profile(&state, 603, "The Matrix", root_id).await;
    db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "qBit".into(),
            kind: "qbittorrent".into(),
            url: qbittorrent.uri(),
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
    for (server, name, priority) in [(&first, "First", 25), (&second, "Second", 10)] {
        db::indexers::create(
            &state.db,
            db::indexers::Values {
                name: name.into(),
                kind: "torznab".into(),
                url: server.uri(),
                api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
                tv_categories: json!([]),
                priority,
                proxy_id: None,
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: false,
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
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    }
    let executor = ApiToolExecutor::new(state);

    let found = executor
        .execute(
            "search_movie_releases",
            json!({ "id": movie_id }),
            &caller(&["search:run"]),
        )
        .await
        .unwrap();
    let releases = found["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{found}");
    let release = &releases[0];
    let sources = release["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{release}");
    assert_eq!(sources[0]["id"], release["id"]);
    assert_eq!(sources[0]["indexerName"], "Second");
    let other_source_id = sources[1]["id"].as_str().expect("source id").to_owned();

    let grabbed = executor
        .execute(
            "grab_release",
            json!({ "id": other_source_id }),
            &caller(&["release:grab"]),
        )
        .await
        .unwrap();
    assert!(grabbed["downloadId"].as_i64().is_some(), "{grabbed}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn manual_release_search_tools_run_successfully() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml_response(GROUPED_SEARCH_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "1"))
        .respond_with(xml_response(&grouped_release_feed("guid-movie-tool")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("limit", "1"))
        .respond_with(xml_response(&tv_release_feed("guid-tv-tool")))
        .expect(2)
        .mount(&server)
        .await;
    let (state, _dir) = state().await;
    let root_id = seed_movie_root(&state, "/movies-search-tools").await;
    let (movie_id, _) = seed_movie_with_profile(&state, 603, "The Matrix", root_id).await;
    let (show_id, episode_id) = seed_show_with_episode(&state, 1001, "Tool Show").await;
    seed_tool_indexer(&state, &server.uri()).await;
    let executor = ApiToolExecutor::new(state);
    let searcher = caller(&["search:run"]);

    let movie = executor
        .execute(
            "search_movie_releases",
            json!({ "id": movie_id }),
            &searcher,
        )
        .await
        .unwrap();
    assert_eq!(movie["releases"].as_array().unwrap().len(), 1, "{movie}");
    let episode = executor
        .execute(
            "search_episode_releases",
            json!({ "episodeId": episode_id }),
            &searcher,
        )
        .await
        .unwrap();
    assert_eq!(
        episode["releases"].as_array().unwrap().len(),
        1,
        "{episode}"
    );
    let season = executor
        .execute(
            "search_season_releases",
            json!({ "showId": show_id, "seasonNumber": 1 }),
            &searcher,
        )
        .await
        .unwrap();
    assert_eq!(season["releases"].as_array().unwrap().len(), 1, "{season}");
    server.verify().await;
}

#[tokio::test]
async fn automatic_search_tools_run_successfully() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml_response(GROUPED_SEARCH_CAPS))
        .mount(&server)
        .await;
    for kind in ["movie", "tvsearch"] {
        Mock::given(method("GET"))
            .and(query_param("t", kind))
            .respond_with(xml_response(&empty_feed()))
            .mount(&server)
            .await;
    }
    let (state, _dir) = state().await;
    let root_id = seed_movie_root(&state, "/movies-search-now-tools").await;
    let (movie_id, _) = seed_movie_with_profile(&state, 603, "The Matrix", root_id).await;
    let (show_id, _) = seed_show_with_episode(&state, 1001, "Tool Show").await;
    seed_tool_indexer(&state, &server.uri()).await;
    let executor = ApiToolExecutor::new(state);
    let searcher = caller(&["search:run"]);

    let movie = executor
        .execute("search_movie_now", json!({ "id": movie_id }), &searcher)
        .await
        .unwrap();
    assert_eq!(movie["searched"], 1, "{movie}");
    assert_eq!(movie["grabbed"], 0, "{movie}");
    let show = executor
        .execute("search_show_now", json!({ "id": show_id }), &searcher)
        .await
        .unwrap();
    assert!(
        show["searched"].as_u64().unwrap_or(0) >= 1,
        "the show search tool ran: {show}"
    );
    assert_eq!(show["grabbed"], 0, "{show}");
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

const NEW_TOOL_NAMES: [&str; 34] = [
    "get_settings",
    "update_settings",
    "get_subtitle_settings",
    "update_subtitle_settings",
    "create_quality_profile",
    "update_quality_profile",
    "delete_quality_profile",
    "create_custom_format",
    "update_custom_format",
    "delete_custom_format",
    "test_custom_formats",
    "update_quality_definition",
    "create_language_profile",
    "update_language_profile",
    "delete_language_profile",
    "list_tags",
    "create_tag",
    "update_tag",
    "delete_tag",
    "list_trash_guides",
    "preview_trash_guides",
    "apply_trash_guides",
    "sync_trash_guides",
    "update_indexer",
    "delete_indexer",
    "list_download_clients",
    "update_download_client",
    "delete_download_client",
    "list_notifications",
    "update_notification",
    "delete_notification",
    "list_root_folders",
    "list_tasks",
    "run_task",
];

#[tokio::test]
async fn new_tools_need_their_permission() {
    let (state, _dir) = state().await;
    let executor = ApiToolExecutor::new(state);
    let denied = caller(&["queue:read"]);
    let names: Vec<&str> = catalog_for(&denied).iter().map(|tool| tool.name).collect();
    for name in NEW_TOOL_NAMES {
        assert!(!names.contains(&name), "denied caller saw {name}");
        assert_eq!(
            executor.execute(name, json!({}), &denied).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
}

#[tokio::test]
async fn settings_and_subtitle_settings_tools_run_and_refuse_credentials() {
    let (state, _dir) = state().await;
    let executor = ApiToolExecutor::new(state.clone());
    let reader = caller(&["settings:read"]);
    let manager = caller(&["settings:manage"]);

    let sections = [
        (
            "search",
            json!({ "minimumSeeders": 7 }),
            "minimumSeeders",
            json!(7),
        ),
        (
            "downloads",
            json!({ "stalledTimeoutMinutes": 65 }),
            "stalledTimeoutMinutes",
            json!(65),
        ),
        (
            "import",
            json!({ "useHardlinks": false }),
            "useHardlinks",
            json!(false),
        ),
        (
            "naming",
            json!({ "renameMovies": false }),
            "renameMovies",
            json!(false),
        ),
        (
            "scoring",
            json!({ "retentionDays": 15 }),
            "retentionDays",
            json!(15),
        ),
        ("tasks", json!({ "paused": true }), "paused", json!(true)),
        (
            "requests",
            json!({ "expiryDays": 12 }),
            "expiryDays",
            json!(12),
        ),
        (
            "recycleBin",
            json!({ "retentionDays": 9 }),
            "retentionDays",
            json!(9),
        ),
        (
            "retention",
            json!({ "auditLogRetentionDays": 31 }),
            "auditLogRetentionDays",
            json!(31),
        ),
        (
            "logs",
            json!({ "retentionDays": 4 }),
            "retentionDays",
            json!(4),
        ),
        (
            "backup",
            json!({ "intervalHours": 12 }),
            "intervalHours",
            json!(12),
        ),
        (
            "notificationsDelivery",
            json!({ "maxAttempts": 6 }),
            "maxAttempts",
            json!(6),
        ),
        (
            "auth",
            json!({ "sessionDays": 14 }),
            "sessionDays",
            json!(14),
        ),
        (
            "ai",
            json!({ "dailyTokenCap": 5000 }),
            "dailyTokenCap",
            json!(5000),
        ),
        (
            "tmdb",
            json!({ "language": "en-GB" }),
            "language",
            json!("en-GB"),
        ),
        (
            "tvdb",
            json!({ "providerOrder": ["tmdb", "tvdb"] }),
            "providerOrder",
            json!(["tmdb", "tvdb"]),
        ),
    ];
    for (section, fields, key, expected) in sections {
        let updated = executor
            .execute("update_settings", json!({ (section): fields }), &manager)
            .await
            .unwrap_or_else(|error| panic!("{section}: {error}"));
        assert_eq!(updated[key], expected, "{section} update");
        assert!(updated.get("path").is_none(), "{section} leaked path");
        assert!(
            updated.get("filesystemWarning").is_none(),
            "{section} leaked filesystem warning"
        );
        assert!(updated.get("apiKey").is_none(), "{section} leaked apiKey");
        let got = executor
            .execute("get_settings", json!({ "section": section }), &reader)
            .await
            .unwrap_or_else(|error| panic!("{section} get: {error}"));
        assert_eq!(got[key], expected, "{section} get");
        assert!(got.get("path").is_none(), "{section} leaked path");
        assert!(
            got.get("filesystemWarning").is_none(),
            "{section} leaked filesystem warning"
        );
        assert!(got.get("apiKey").is_none(), "{section} leaked apiKey");
    }

    assert_eq!(
        executor
            .execute("get_settings", json!({ "section": "search" }), &manager)
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute(
                "update_settings",
                json!({ "search": { "minimumSeeders": 1 } }),
                &reader
            )
            .await,
        Err(ToolError::Forbidden)
    );

    for args in [
        json!({ "unknown": { "x": 1 } }),
        json!({
            "search": { "minimumSeeders": 1 },
            "downloads": { "stalledTimeoutMinutes": 1 }
        }),
        json!({ "search": {} }),
        json!({ "tmdb": { "apiKey": "secret" } }),
        json!({ "search": { "url": "http://example.test" } }),
        json!({ "recycleBin": { "path": "/tmp/recycle" } }),
    ] {
        assert!(
            matches!(
                validate_arguments("update_settings", &args),
                Err(ToolError::InvalidArguments(_))
            ),
            "{args}"
        );
        assert!(
            matches!(
                executor
                    .execute("update_settings", args.clone(), &manager)
                    .await,
                Err(ToolError::InvalidArguments(_))
            ),
            "{args}"
        );
    }
    assert!(
        db::ai_approvals::list_pending(&state.db)
            .await
            .unwrap()
            .is_empty()
    );

    let library_reader = caller(&["library:read"]);
    let subtitles_manager = caller(&["subtitles:manage"]);
    let before = executor
        .execute("get_subtitle_settings", json!({}), &library_reader)
        .await
        .unwrap();
    assert!(before["minimumScore"].is_number());
    assert!(before.get("apiKey").is_none());
    assert!(before.get("username").is_none());
    assert!(before.get("password").is_none());

    let profile = db::subtitles::create_profile(
        &state.db,
        db::subtitles::Values {
            name: "English".into(),
            items: json!([{ "language": "en", "kind": "normal" }]),
            cutoff: None,
        },
    )
    .await
    .unwrap();
    let set = executor
        .execute(
            "update_subtitle_settings",
            json!({ "defaultProfileId": profile.id, "minimumScore": 70 }),
            &subtitles_manager,
        )
        .await
        .unwrap();
    assert_eq!(set["defaultProfileId"], profile.id);
    assert_eq!(set["minimumScore"], 70);
    let cleared = executor
        .execute(
            "update_subtitle_settings",
            json!({ "defaultProfileId": null, "excludeMachineTranslated": true }),
            &subtitles_manager,
        )
        .await
        .unwrap();
    assert!(cleared["defaultProfileId"].is_null());
    assert_eq!(cleared["excludeMachineTranslated"], true);

    for args in [
        json!({ "apiKey": "secret" }),
        json!({ "username": "user" }),
        json!({ "password": "secret" }),
    ] {
        assert!(
            matches!(
                validate_arguments("update_subtitle_settings", &args),
                Err(ToolError::InvalidArguments(_))
            ),
            "{args}"
        );
        assert!(
            matches!(
                executor
                    .execute("update_subtitle_settings", args.clone(), &subtitles_manager)
                    .await,
                Err(ToolError::InvalidArguments(_))
            ),
            "{args}"
        );
    }
    assert_eq!(
        executor
            .execute("get_subtitle_settings", json!({}), &caller(&["queue:read"]))
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute(
                "update_subtitle_settings",
                json!({ "minimumScore": 50 }),
                &library_reader
            )
            .await,
        Err(ToolError::Forbidden)
    );
}

#[tokio::test]
async fn profile_format_quality_language_and_tag_tools_run() {
    let (state, _dir) = state().await;
    let executor = ApiToolExecutor::new(state.clone());
    let profiles = caller(&["profiles:manage"]);
    let profiles_read = caller(&["profiles:read"]);
    let subtitles = caller(&["subtitles:manage"]);
    let library_reader = caller(&["library:read"]);
    let editor = caller(&["library:edit"]);

    let quality = Quality::WebDl1080p.id();
    let created = executor
        .execute(
            "create_quality_profile",
            json!({
                "name": "Tool Profile",
                "mediaKind": "movie",
                "cutoff": quality,
                "items": [{ "type": "quality", "qualityId": quality, "allowed": true }]
            }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(created["name"], "Tool Profile");
    let profile_id = created["id"].as_i64().unwrap();
    let updated = executor
        .execute(
            "update_quality_profile",
            json!({ "id": profile_id, "name": "Tool Profile 2", "protocolPreference": null }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(updated["name"], "Tool Profile 2");
    assert!(updated["protocolPreference"].is_null());
    assert_eq!(
        executor
            .execute(
                "delete_quality_profile",
                json!({ "id": profile_id }),
                &profiles
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::profiles::find(&state.db, profile_id as i32)
            .await
            .unwrap()
            .is_none()
    );

    let format = executor
        .execute(
            "create_custom_format",
            json!({
                "name": "Tool HDR",
                "specifications": [{
                    "name": "x265",
                    "implementation": "ReleaseTitleSpecification",
                    "required": true,
                    "fields": [{ "name": "value", "value": "x265" }]
                }]
            }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(format["name"], "Tool HDR");
    let format_id = format["id"].as_i64().unwrap();
    let renamed = executor
        .execute(
            "update_custom_format",
            json!({ "id": format_id, "name": "Tool HDR 2" }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(renamed["name"], "Tool HDR 2");
    let tested = executor
        .execute(
            "test_custom_formats",
            json!({ "releaseName": "Movie.2020.1080p.x265", "sizeBytes": 1000 }),
            &profiles_read,
        )
        .await
        .unwrap();
    assert_eq!(tested["matchedFormats"][0]["id"], format_id);
    assert_eq!(
        executor
            .execute(
                "delete_custom_format",
                json!({ "id": format_id }),
                &profiles
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::custom_formats::find(&state.db, format_id as i32)
            .await
            .unwrap()
            .is_none()
    );

    let definition = executor
        .execute(
            "update_quality_definition",
            json!({
                "mediaKind": "movie",
                "qualityId": quality,
                "minSize": 20.0,
                "preferredSize": 60.0,
                "maxSize": 120.0
            }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(definition["minSize"], 20.0);
    assert_eq!(definition["preferredSize"], 60.0);
    assert_eq!(definition["maxSize"], 120.0);
    let cleared = executor
        .execute(
            "update_quality_definition",
            json!({ "qualityId": quality, "preferredSize": null }),
            &profiles,
        )
        .await
        .unwrap();
    assert_eq!(cleared["mediaKind"], "movie");
    assert!(cleared["preferredSize"].is_null());
    assert_eq!(cleared["minSize"], 20.0);

    let language = executor
        .execute(
            "create_language_profile",
            json!({
                "name": "Tool English",
                "items": [{ "language": "en", "kind": "normal" }],
                "cutoff": 0
            }),
            &subtitles,
        )
        .await
        .unwrap();
    assert_eq!(language["name"], "Tool English");
    let language_id = language["id"].as_i64().unwrap();
    let replaced = executor
        .execute(
            "update_language_profile",
            json!({
                "id": language_id,
                "name": "Tool English 2",
                "items": [{ "language": "en", "kind": "normal" }]
            }),
            &subtitles,
        )
        .await
        .unwrap();
    assert_eq!(replaced["name"], "Tool English 2");
    assert!(replaced["cutoff"].is_null());
    assert_eq!(
        executor
            .execute(
                "delete_language_profile",
                json!({ "id": language_id }),
                &subtitles
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::subtitles::find_profile(&state.db, language_id as i32)
            .await
            .unwrap()
            .is_none()
    );

    let tags = executor
        .execute("list_tags", json!({}), &library_reader)
        .await
        .unwrap();
    assert!(tags.is_array());
    let tag = executor
        .execute("create_tag", json!({ "label": "Tool-Tag" }), &editor)
        .await
        .unwrap();
    assert_eq!(tag["label"], "tool-tag");
    let tag_id = tag["id"].as_i64().unwrap();
    let renamed_tag = executor
        .execute(
            "update_tag",
            json!({ "id": tag_id, "label": "Renamed-Tag" }),
            &editor,
        )
        .await
        .unwrap();
    assert_eq!(renamed_tag["label"], "renamed-tag");
    assert_eq!(
        executor
            .execute("delete_tag", json!({ "id": tag_id }), &editor)
            .await,
        Ok(Value::Null)
    );

    for name in [
        "create_quality_profile",
        "update_quality_profile",
        "delete_quality_profile",
        "create_custom_format",
        "update_custom_format",
        "delete_custom_format",
    ] {
        assert_eq!(
            executor.execute(name, json!({}), &library_reader).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
    for name in [
        "create_language_profile",
        "update_language_profile",
        "delete_language_profile",
    ] {
        assert_eq!(
            executor.execute(name, json!({}), &library_reader).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
    for name in ["create_tag", "update_tag", "delete_tag"] {
        assert_eq!(
            executor.execute(name, json!({}), &library_reader).await,
            Err(ToolError::Forbidden),
            "{name}"
        );
    }
}

#[tokio::test]
async fn trash_guide_tools_list_filter_preview_apply_and_sync() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;
    let (state, _dir) = state().await;
    let state = state.with_trash_source(unseenarr_core::trash::Source {
        commits: format!("{}/commits/master", server.uri()),
        archive: format!("{}/zip", server.uri()),
    });
    let hdr: Value = serde_json::from_str(include_str!(
        "../../../fixtures/trash_guides/docs/json/radarr/cf/hdr.json"
    ))
    .unwrap();
    let hdr_show: Value = serde_json::from_str(include_str!(
        "../../../fixtures/trash_guides/docs/json/sonarr/cf/hdr.json"
    ))
    .unwrap();
    let tier: Value = serde_json::from_str(include_str!(
        "../../../fixtures/trash_guides/docs/json/radarr/cf/web-tier-01.json"
    ))
    .unwrap();
    let hdr_id = hdr["trash_id"].as_str().unwrap().to_owned();
    let tier_id = tier["trash_id"].as_str().unwrap().to_owned();
    db::trash_guides::sync(
        &state.db,
        vec![
            db::trash_guides::Values {
                kind: unseenarr_core::trash::Kind::CustomFormat,
                media_kind: "movie".into(),
                trash_id: hdr_id.clone(),
                name: hdr["name"].as_str().unwrap().to_owned(),
                description: None,
                trash_url: None,
                data: hdr.clone(),
                guide_commit: "commit".into(),
            },
            db::trash_guides::Values {
                kind: unseenarr_core::trash::Kind::CustomFormat,
                media_kind: "movie".into(),
                trash_id: tier_id.clone(),
                name: tier["name"].as_str().unwrap().to_owned(),
                description: None,
                trash_url: None,
                data: tier.clone(),
                guide_commit: "commit".into(),
            },
            db::trash_guides::Values {
                kind: unseenarr_core::trash::Kind::CustomFormat,
                media_kind: "show".into(),
                trash_id: hdr_show["trash_id"].as_str().unwrap().to_owned(),
                name: hdr_show["name"].as_str().unwrap().to_owned(),
                description: None,
                trash_url: None,
                data: hdr_show.clone(),
                guide_commit: "commit".into(),
            },
        ],
    )
    .await
    .unwrap();

    let executor = ApiToolExecutor::new(state.clone());
    let reader = caller(&["profiles:read"]);
    let manager = caller(&["profiles:manage"]);
    let tasks = caller(&["system:tasks"]);

    let all = executor
        .execute("list_trash_guides", json!({}), &reader)
        .await
        .unwrap();
    assert_eq!(all["total"], 3);
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    let item = all["items"][0].as_object().unwrap();
    let mut keys: Vec<&str> = item.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "keepInSync",
            "kind",
            "mediaKind",
            "name",
            "state",
            "trashId"
        ]
    );

    let matching = executor
        .execute(
            "list_trash_guides",
            json!({ "mediaKind": "movie", "query": "hdr", "kind": "custom_format", "state": "not_applied" }),
            &reader,
        )
        .await
        .unwrap();
    assert_eq!(matching["total"], 1);
    assert_eq!(matching["items"][0]["trashId"], hdr_id);

    let limited = executor
        .execute("list_trash_guides", json!({ "limit": 1 }), &reader)
        .await
        .unwrap();
    assert_eq!(limited["total"], 3);
    assert_eq!(limited["items"].as_array().unwrap().len(), 1);
    for bad in [
        json!({ "limit": 0 }),
        json!({ "limit": 101 }),
        json!({ "kind": "wrong" }),
        json!({ "mediaKind": "wrong" }),
        json!({ "state": "wrong" }),
    ] {
        assert!(
            matches!(
                executor
                    .execute("list_trash_guides", bad.clone(), &reader)
                    .await,
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad}"
        );
    }

    let apply_args = json!({
        "items": [{ "kind": "custom_format", "trashId": hdr_id }]
    });
    let preview = executor
        .execute("preview_trash_guides", apply_args.clone(), &manager)
        .await
        .unwrap();
    assert_eq!(preview["dryRun"], true);
    assert_eq!(preview["changes"][0]["action"], "create");
    assert!(
        db::custom_formats::list(&state.db)
            .await
            .unwrap()
            .is_empty()
    );
    let applied = executor
        .execute("apply_trash_guides", apply_args, &manager)
        .await
        .unwrap();
    assert_eq!(applied["dryRun"], false);
    assert_eq!(applied["changes"][0]["action"], "create");
    let formats = db::custom_formats::list(&state.db).await.unwrap();
    assert_eq!(formats.len(), 1);
    assert_eq!(formats[0].name, "HDR");
    assert_eq!(formats[0].trash_id.as_deref(), Some(hdr_id.as_str()));
    assert!(
        matches!(
            validate_arguments(
                "apply_trash_guides",
                &json!({ "items": [], "dryRun": true })
            ),
            Err(ToolError::InvalidArguments(_))
        ),
        "dryRun must not be accepted from the model"
    );
    assert!(
        matches!(
            validate_arguments("apply_trash_guides", &json!({ "items": [] })),
            Err(ToolError::InvalidArguments(_))
        ),
        "an empty items list must be refused"
    );
    for invalid in [
        json!({ "items": [{ "kind": "custom_format", "trashId": hdr_id, "force": true }] }),
        json!({ "items": [{ "kind": "wrong", "trashId": hdr_id }] }),
        json!({ "items": [{ "kind": "custom_format", "trashId": hdr_id, "mediaKind": "wrong" }] }),
    ] {
        assert!(
            matches!(
                validate_arguments("apply_trash_guides", &invalid),
                Err(ToolError::InvalidArguments(_))
            ),
            "{invalid}"
        );
    }

    let synced = executor
        .execute("sync_trash_guides", json!({}), &tasks)
        .await
        .unwrap();
    assert_eq!(synced["changed"], false);
    assert_eq!(synced["added"], 0);
    assert_eq!(synced["updated"], 0);
    assert_eq!(synced["removed"], 0);

    assert_eq!(
        executor
            .execute("preview_trash_guides", json!({ "items": [] }), &reader)
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute("list_trash_guides", json!({}), &caller(&["library:read"]))
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute("sync_trash_guides", json!({}), &manager)
            .await,
        Err(ToolError::Forbidden)
    );
}

#[tokio::test]
async fn indexer_client_and_notification_tools_omit_secrets_urls_and_paths() {
    let (state, _dir) = state().await;
    let secret = |text: &str| db::secret::encrypt(&state.secrets, &db::secret::Secret::new(text));
    let indexer = db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: "Tool Indexer".into(),
            kind: "torznab".into(),
            url: "http://indexer.secret/api".into(),
            api_key: secret("indexer-key"),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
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
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let client = db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "Tool Client".into(),
            kind: "qbittorrent".into(),
            url: "http://client.secret:8080".into(),
            username: Some("secret-user".into()),
            password: Some(secret("secret-password")),
            api_key: Some(secret("client-api-key")),
            category: "radarr".into(),
            remote_path: Some("/remote/secret".into()),
            local_path: Some("/local/secret".into()),
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let target = db::notifications::create(
        &state.db,
        db::notifications::Values {
            name: "Tool Hook".into(),
            kind: "webhook".into(),
            url: secret("https://hook.secret/token"),
            events: vec!["grabbed".into()],
            enabled: true,
        },
    )
    .await
    .unwrap();

    let executor = ApiToolExecutor::new(state.clone());
    let indexer_reader = caller(&["indexers:read"]);
    let indexers = executor
        .execute("list_indexers", json!({}), &indexer_reader)
        .await
        .unwrap();
    assert!(indexers[0].get("url").is_none());
    assert!(!indexers.to_string().contains("indexer.secret"));
    let one_indexer = executor
        .execute(
            "get_indexer",
            json!({ "id": indexer.model.id }),
            &indexer_reader,
        )
        .await
        .unwrap();
    assert!(one_indexer.get("url").is_none());
    let indexers_manager = caller(&["indexers:manage"]);
    let updated_indexer = executor
        .execute(
            "update_indexer",
            json!({ "id": indexer.model.id, "name": "Tool Indexer 2", "priority": 10 }),
            &indexers_manager,
        )
        .await
        .unwrap();
    assert_eq!(updated_indexer["name"], "Tool Indexer 2");
    assert_eq!(updated_indexer["priority"], 10);
    assert!(updated_indexer.get("url").is_none());
    assert!(!updated_indexer.to_string().contains("indexer.secret"));
    assert!(updated_indexer.get("apiKey").is_none());
    assert!(!updated_indexer.to_string().contains("indexer-key"));
    assert_eq!(
        executor
            .execute(
                "delete_indexer",
                json!({ "id": indexer.model.id }),
                &indexers_manager
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::indexers::find(&state.db, indexer.model.id)
            .await
            .unwrap()
            .is_none()
    );

    let clients_reader = caller(&["clients:read"]);
    let clients_manager = caller(&["clients:manage"]);
    let clients = executor
        .execute("list_download_clients", json!({}), &clients_reader)
        .await
        .unwrap();
    assert_eq!(clients[0]["id"], client.model.id);
    for key in [
        "url",
        "username",
        "remotePath",
        "localPath",
        "password",
        "apiKey",
    ] {
        assert!(clients[0].get(key).is_none(), "client leaked {key}");
    }
    let clients_text = clients.to_string();
    for leaked in [
        "client.secret",
        "secret-user",
        "/remote/secret",
        "/local/secret",
    ] {
        assert!(!clients_text.contains(leaked), "clients leaked {leaked}");
    }
    let updated_client = executor
        .execute(
            "update_download_client",
            json!({ "id": client.model.id, "name": "Tool Client 2", "category": "tv" }),
            &clients_manager,
        )
        .await
        .unwrap();
    assert_eq!(updated_client["name"], "Tool Client 2");
    assert_eq!(updated_client["category"], "tv");
    for key in [
        "url",
        "username",
        "remotePath",
        "localPath",
        "password",
        "apiKey",
    ] {
        assert!(updated_client.get(key).is_none(), "client leaked {key}");
    }
    assert!(!updated_client.to_string().contains("client.secret"));
    assert_eq!(
        executor
            .execute(
                "delete_download_client",
                json!({ "id": client.model.id }),
                &clients_manager
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::download_clients::find(&state.db, client.model.id)
            .await
            .unwrap()
            .is_none()
    );

    let settings_reader = caller(&["settings:read"]);
    let settings_manager = caller(&["settings:manage"]);
    let notifications = executor
        .execute("list_notifications", json!({}), &settings_reader)
        .await
        .unwrap();
    assert_eq!(notifications[0]["id"], target.id);
    assert!(notifications[0].get("url").is_none());
    assert!(!notifications.to_string().contains("hook.secret"));
    let updated_notification = executor
        .execute(
            "update_notification",
            json!({ "id": target.id, "name": "Tool Hook 2", "enabled": false }),
            &settings_manager,
        )
        .await
        .unwrap();
    assert_eq!(updated_notification["name"], "Tool Hook 2");
    assert_eq!(updated_notification["enabled"], false);
    assert!(updated_notification.get("url").is_none());
    assert_eq!(
        executor
            .execute(
                "delete_notification",
                json!({ "id": target.id }),
                &settings_manager
            )
            .await,
        Ok(Value::Null)
    );
    assert!(
        db::notifications::find(&state.db, target.id)
            .await
            .unwrap()
            .is_none()
    );

    for (tool, args) in [
        ("update_indexer", json!({ "id": 1, "url": "http://x" })),
        ("update_indexer", json!({ "id": 1, "apiKey": "k" })),
        ("update_indexer", json!({ "id": 1, "username": "u" })),
        (
            "update_download_client",
            json!({ "id": 1, "url": "http://x" }),
        ),
        (
            "update_download_client",
            json!({ "id": 1, "username": "u" }),
        ),
        (
            "update_download_client",
            json!({ "id": 1, "password": "p" }),
        ),
        ("update_download_client", json!({ "id": 1, "apiKey": "k" })),
        (
            "update_download_client",
            json!({ "id": 1, "localPath": "/x" }),
        ),
        (
            "update_download_client",
            json!({ "id": 1, "remotePath": "/x" }),
        ),
        (
            "update_notification",
            json!({ "id": 1, "url": "https://x" }),
        ),
    ] {
        assert!(
            matches!(
                validate_arguments(tool, &args),
                Err(ToolError::InvalidArguments(_))
            ),
            "{tool}: {args}"
        );
        let manager = match tool {
            "update_indexer" => &indexers_manager,
            "update_download_client" => &clients_manager,
            _ => &settings_manager,
        };
        assert!(
            matches!(
                executor.execute(tool, args.clone(), manager).await,
                Err(ToolError::InvalidArguments(_))
            ),
            "executor {tool}: {args}"
        );
    }
}

#[tokio::test]
async fn update_indexer_accepts_the_search_switches() {
    let (state, _dir) = state().await;
    let indexer = db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: "Switch Indexer".into(),
            kind: "torznab".into(),
            url: "http://indexer.test/api".into(),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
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
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let executor = ApiToolExecutor::new(state.clone());
    let manager = caller(&["indexers:manage"]);
    let args = json!({
        "id": indexer.model.id,
        "enableRss": false,
        "enableAutomaticSearch": false,
        "enableInteractiveSearch": true,
    });
    assert!(
        validate_arguments("update_indexer", &args).is_ok(),
        "{:?}",
        validate_arguments("update_indexer", &args)
    );
    let updated = executor
        .execute("update_indexer", args, &manager)
        .await
        .unwrap();
    assert_eq!(updated["enableRss"], false);
    assert_eq!(updated["enableAutomaticSearch"], false);
    assert_eq!(updated["enableInteractiveSearch"], true);
    let stored = db::indexers::find(&state.db, indexer.model.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.model.enable_rss);
    assert!(!stored.model.enable_automatic_search);
    assert!(stored.model.enable_interactive_search);
}

#[tokio::test]
async fn root_folder_task_and_run_task_tools_work_and_omit_host_paths() {
    let (state, dir) = state().await;
    let root_path = dir.path().join("root-label");
    std::fs::create_dir_all(&root_path).unwrap();
    let root_id = seed_movie_root(&state, &root_path.to_string_lossy()).await;
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let task = Task::new(
        "test.tool task",
        Interval::Fixed(3600),
        Arc::new(|| Box::pin(async { Ok(None) })),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler);
    let executor = ApiToolExecutor::new(state);
    let folders_reader = caller(&["settings:read"]);
    let folders = executor
        .execute("list_root_folders", json!({}), &folders_reader)
        .await
        .unwrap();
    let folder = folders
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["id"] == root_id)
        .expect("root folder listed");
    assert_eq!(folder["name"], "root-label");
    assert_eq!(folder["mediaKind"], "movie");
    assert_eq!(folder["libraryId"], library_id);
    let folder_keys: Vec<&str> = folder
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(folder_keys.len(), 4, "{folder}");
    assert!(folder.get("path").is_none());
    assert!(
        !folders
            .to_string()
            .contains(&root_path.to_string_lossy().to_string())
    );

    let tasks = caller(&["system:tasks"]);
    let listed = executor
        .execute("list_tasks", json!({}), &tasks)
        .await
        .unwrap();
    let task_row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["name"] == "test.tool task")
        .expect("task listed");
    assert!(task_row.get("lastError").is_none(), "{task_row}");
    let ran = executor
        .execute("run_task", json!({ "name": "test.tool task" }), &tasks)
        .await
        .unwrap();
    assert_eq!(ran["name"], "test.tool task");
    assert!(ran.get("lastError").is_none(), "{ran}");

    for bad in ["", "../x", "a/b", "a?b", "a#b", "a%b"] {
        let args = json!({ "name": bad });
        assert!(
            matches!(
                validate_arguments("run_task", &args),
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad:?}"
        );
        assert!(
            matches!(
                executor.execute("run_task", args, &tasks).await,
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(
        executor
            .execute("list_tasks", json!({}), &caller(&["settings:read"]))
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute(
                "run_task",
                json!({ "name": "test.tool task" }),
                &folders_reader
            )
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute("list_root_folders", json!({}), &caller(&["system:tasks"]))
            .await,
        Err(ToolError::Forbidden)
    );
}

#[test]
fn every_approval_tool_has_argument_validation_and_effective_arguments() {
    let minimal = |name: &str| match name {
        "add_movie" => json!({ "tmdbId": 603, "rootFolderId": 1, "qualityProfileIds": [1] }),
        "set_monitored" => json!({ "target": "movie", "id": 1, "monitored": true }),
        "request_media" => json!({ "targetKind": "movie", "tmdbId": 603, "rootFolderId": 1 }),
        "grab_release" => json!({ "id": "release" }),
        "retry_queue_item" => json!({ "id": 1 }),
        "match_queue_item" => json!({ "id": 1, "movieId": 1 }),
        "remove_queue_item" => json!({ "id": 1 }),
        "delete_movie" | "delete_show" => json!({ "id": 1 }),
        "delete_file" => json!({ "movieId": 1, "fileId": 1 }),
        "update_settings" => json!({ "search": { "minimumSeeders": 1 } }),
        "update_subtitle_settings" => json!({ "minimumScore": 10 }),
        "create_quality_profile" => json!({
            "name": "Profile",
            "cutoff": 7,
            "items": [{ "type": "quality", "qualityId": 7, "allowed": true }]
        }),
        "update_quality_profile" => json!({ "id": 1, "name": "Profile" }),
        "delete_quality_profile" => json!({ "id": 1 }),
        "create_custom_format" => json!({ "name": "Format" }),
        "update_custom_format" => json!({ "id": 1, "name": "Format" }),
        "delete_custom_format" => json!({ "id": 1 }),
        "update_quality_definition" => json!({ "qualityId": 7, "minSize": 1.0 }),
        "create_language_profile" => json!({ "name": "English", "items": [] }),
        "update_language_profile" => json!({ "id": 1, "name": "English", "items": [] }),
        "delete_language_profile" => json!({ "id": 1 }),
        "create_tag" => json!({ "label": "tag" }),
        "update_tag" => json!({ "id": 1, "label": "tag" }),
        "delete_tag" => json!({ "id": 1 }),
        "apply_trash_guides" => json!({
            "items": [{ "kind": "custom_format", "trashId": "x" }]
        }),
        "sync_trash_guides" => json!({}),
        "update_indexer" => json!({ "id": 1, "name": "Indexer" }),
        "delete_indexer" => json!({ "id": 1 }),
        "update_download_client" => json!({ "id": 1, "name": "Client" }),
        "delete_download_client" => json!({ "id": 1 }),
        "update_notification" => json!({ "id": 1, "name": "Target" }),
        "delete_notification" => json!({ "id": 1 }),
        "run_task" => json!({ "name": "test.task" }),
        "add_show" => json!({ "tmdbId": 1001, "rootFolderId": 1 }),
        "search_movie_now" | "search_show_now" => json!({ "id": 1 }),
        "set_season_monitored" => {
            json!({ "showId": 1, "seasonNumber": 1, "monitored": true })
        }
        "set_episode_monitored" => {
            json!({ "showId": 1, "episodeId": 1, "monitored": true })
        }
        "approve_request" | "cancel_request" | "remove_blocklist_item" => {
            json!({ "id": 1 })
        }
        "deny_request" => json!({ "id": 1 }),
        "scan_movie_subtitles" | "scan_show_subtitles" => json!({ "id": 1 }),
        "download_movie_subtitle" => json!({
            "movieId": 1,
            "fileId": 1,
            "providerId": "p",
            "language": "en",
            "kind": "normal",
        }),
        "download_episode_subtitle" => json!({
            "showId": 1,
            "fileId": 1,
            "providerId": "p",
            "language": "en",
            "kind": "normal",
        }),
        "update_collection" => json!({ "id": 1, "monitored": true }),
        other => panic!("no minimal arguments for approval tool `{other}`"),
    };
    for tool in tools::catalog().tools() {
        if !tool.risk.requires_approval() {
            continue;
        }
        let args = minimal(tool.name);
        assert!(
            validate_arguments(tool.name, &args).is_ok(),
            "{} rejected valid arguments: {:?}",
            tool.name,
            validate_arguments(tool.name, &args)
        );
        assert!(
            effective_arguments(tool.name, &args).is_some(),
            "{} has no effective arguments entry",
            tool.name
        );
    }
}

#[test]
fn update_tools_must_change_at_least_one_field() {
    let empty = [
        ("update_subtitle_settings", json!({})),
        ("update_quality_profile", json!({ "id": 1 })),
        ("update_custom_format", json!({ "id": 1 })),
        ("update_quality_definition", json!({ "qualityId": 7 })),
        (
            "update_quality_definition",
            json!({ "qualityId": 7, "mediaKind": "movie" }),
        ),
        ("update_indexer", json!({ "id": 1 })),
        ("update_download_client", json!({ "id": 1 })),
        ("update_notification", json!({ "id": 1 })),
        ("update_collection", json!({ "id": 1 })),
    ];
    for (tool, args) in empty {
        assert!(
            matches!(
                validate_arguments(tool, &args),
                Err(ToolError::InvalidArguments(_))
            ),
            "{tool}: {args}"
        );
    }
    for (tool, args) in [
        (
            "update_subtitle_settings",
            json!({ "defaultProfileId": null }),
        ),
        (
            "update_quality_profile",
            json!({ "id": 1, "protocolPreference": null }),
        ),
        (
            "update_quality_definition",
            json!({ "qualityId": 7, "preferredSize": null }),
        ),
        ("update_custom_format", json!({ "id": 1, "name": "Format" })),
        ("update_indexer", json!({ "id": 1, "tags": [] })),
        ("update_download_client", json!({ "id": 1, "tags": [] })),
        ("update_notification", json!({ "id": 1, "events": [] })),
        (
            "update_collection",
            json!({ "id": 1, "minimumAvailability": "released" }),
        ),
    ] {
        assert!(validate_arguments(tool, &args).is_ok(), "{tool}: {args}");
    }
}

async fn seed_show_with_episode(state: &AppState, tmdb_id: i32, title: &str) -> (i32, i32) {
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    seed_show_in_library_with_episode(state, library_id, tmdb_id, title).await
}

async fn seed_show_in_library_with_episode(
    state: &AppState,
    library_id: i32,
    tmdb_id: i32,
    title: &str,
) -> (i32, i32) {
    let root = root_folders::ActiveModel {
        path: Set(format!("/shows-tools-{library_id}-{tmdb_id}")),
        media_kind: Set("show".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(tmdb_id + 8000)),
        tmdb_id: Set(Some(tmdb_id)),
        metadata_provider: Set("tmdb".into()),
        title: Set(title.into()),
        sort_title: Set(title.to_lowercase()),
        year: Set(2024),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(root.id),
        folder_name: Set(title.into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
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
    let episode = episodes::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        episode_number: Set(1),
        title: Set("Pilot".into()),
        air_date: Set(Some("2020-01-01".into())),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    (show.id, episode.id)
}

fn json_response(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn xml_response(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "application/xml")
}

const GROUPED_SEARCH_CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <limits max="1" default="1" />
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="q,imdbid,tmdbid"/>
    <tv-search available="yes" supportedParams="q,imdbid,tvdbid,season,ep"/>
  </searching>
  <categories>
    <category id="2000" name="Movies"/>
    <category id="5000" name="TV"/>
  </categories>
</caps>"#;

fn grouped_release_feed(guid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-GRP</title>
      <guid>{guid}</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>8589934592</size>
      <enclosure url="http://tracker.example/dl/{guid}.torrent" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="45" />
      <torznab:attr name="infohash" value="aaaabbbbccccddddeeeeffff0000111122223333" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333" />
    </item>
  </channel>
</rss>"#
    )
}

fn tv_release_feed(guid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Tool.Show.S01E01.1080p.WEB-DL.x264-GRP</title>
      <guid>{guid}</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <size>1073741824</size>
      <enclosure url="http://tracker.example/dl/{guid}.torrent" length="1073741824" type="application/x-bittorrent" />
      <torznab:attr name="category" value="5000" />
      <torznab:attr name="seeders" value="20" />
      <torznab:attr name="peers" value="25" />
      <torznab:attr name="infohash" value="cccccccccccccccccccccccccccccccccccccccc" />
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc" />
    </item>
  </channel>
</rss>"#
    )
}

fn empty_feed() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel></channel>
</rss>"#
        .to_owned()
}

#[tokio::test]
async fn lookup_tools_find_movies_and_shows() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(json_response(TMDB_SEARCH, 200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(json_response(TMDB_TV_SEARCH, 200))
        .expect(1)
        .mount(&server)
        .await;
    let (mut state, _dir) = state().await;
    state.tmdb_base_url = server.uri();
    db::settings::set_secret(
        &state.db,
        &state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new("fixture-key-0123456789abcdef"),
    )
    .await
    .unwrap();
    let executor = ApiToolExecutor::new(state);
    let adder = caller(&["library:add"]);

    let movies = executor
        .execute("lookup_movies", json!({ "term": "the matrix" }), &adder)
        .await
        .unwrap();
    assert_eq!(movies.as_array().unwrap().len(), 3);
    assert_eq!(movies[0]["tmdbId"], 603);
    assert_eq!(movies[0]["title"], "The Matrix");

    let shows = executor
        .execute("lookup_shows", json!({ "term": "test" }), &adder)
        .await
        .unwrap();
    assert_eq!(shows.as_array().unwrap().len(), 2);
    assert_eq!(shows[0]["tmdbId"], 1001);
    assert_eq!(shows[0]["title"], "Test Show");

    assert!(matches!(
        executor.execute("lookup_movies", json!({}), &adder).await,
        Err(ToolError::InvalidArguments(_))
    ));
    assert_eq!(
        executor
            .execute(
                "lookup_shows",
                json!({ "term": "test" }),
                &caller(&["library:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
}

#[tokio::test]
async fn add_show_runs_through_its_backing_route_and_emits_show_added() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001"))
        .respond_with(json_response(TMDB_TV, 200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/1"))
        .respond_with(json_response(TMDB_TV_S1, 200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/2"))
        .respond_with(json_response(TMDB_TV_S2, 200))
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
    let root_path = dir.path().join("shows");
    std::fs::create_dir_all(&root_path).unwrap();
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let root = root_folders::ActiveModel {
        path: Set(root_path.to_string_lossy().into_owned()),
        media_kind: Set("show".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let executor = ApiToolExecutor::new(state.clone());
    let adder = caller(&["library:add"]);

    let added = executor
        .execute(
            "add_show",
            json!({ "tmdbId": 1001, "rootFolderId": root.id }),
            &adder,
        )
        .await
        .unwrap();
    assert_eq!(added["tmdbId"], 1001);
    assert_eq!(added["tvdbId"], 2001);
    assert_eq!(added["title"], "Test Show");
    assert_eq!(added["monitored"], true);
    let show_id = added["id"].as_i64().unwrap();

    let events = db::events::list(&state.db).await.unwrap();
    let event = events
        .iter()
        .find(|event| event.kind == "show.added")
        .expect("show.added event");
    assert_eq!(event.payload["showId"], json!(show_id));
    assert_eq!(event.payload["tmdbId"], json!(1001));
    assert_eq!(event.payload["tvdbId"], json!(2001));
    assert_eq!(event.payload["libraryId"], json!(library_id));
    assert_eq!(event.actor, "user-1");
    assert_eq!(event.dedupe_key, Some(format!("show:{show_id}")));

    for bad in [
        json!({ "rootFolderId": root.id }),
        json!({ "tmdbId": 1001, "rootFolderId": root.id, "seriesType": "wrong" }),
        json!({ "tmdbId": 1001, "rootFolderId": root.id, "monitorNewItems": "some" }),
        json!({ "tmdbId": 1001, "rootFolderId": root.id, "monitorOption": "wrong" }),
    ] {
        assert!(
            matches!(
                validate_arguments("add_show", &bad),
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad}"
        );
        assert!(
            matches!(
                executor.execute("add_show", bad.clone(), &adder).await,
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn season_and_episode_monitoring_tools_change_the_flags() {
    let (state, _dir) = state().await;
    let (show_id, episode_id) = seed_show_with_episode(&state, 1001, "Tool Show").await;
    let executor = ApiToolExecutor::new(state);
    let editor = caller(&["library:edit"]);

    let updated = executor
        .execute(
            "set_season_monitored",
            json!({ "showId": show_id, "seasonNumber": 1, "monitored": false }),
            &editor,
        )
        .await
        .unwrap();
    assert_eq!(updated["seasons"][0]["monitored"], false);
    assert_eq!(updated["seasons"][0]["episodes"][0]["monitored"], false);

    let updated = executor
        .execute(
            "set_episode_monitored",
            json!({ "showId": show_id, "episodeId": episode_id, "monitored": true }),
            &editor,
        )
        .await
        .unwrap();
    assert_eq!(updated["seasons"][0]["monitored"], false);
    assert_eq!(updated["seasons"][0]["episodes"][0]["monitored"], true);

    assert_eq!(
        executor
            .execute(
                "set_season_monitored",
                json!({ "showId": show_id, "seasonNumber": 1, "monitored": false }),
                &caller(&["library:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
}

#[tokio::test]
async fn request_decision_tools_run_and_emit_their_events() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(json_response(TMDB_MOVIE, 200))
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
    db::testing::insert_user(&state.db, "user-1").await;
    db::testing::insert_user(&state.db, "other-user").await;
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let root_path = dir.path().join("movies");
    std::fs::create_dir_all(&root_path).unwrap();
    let root = root_folders::ActiveModel {
        path: Set(root_path.to_string_lossy().into_owned()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("default movie profile");

    let insert_request = |requester: &str, title: &str| {
        let db = state.db.clone();
        let root_id = root.id;
        let profile_id = profile.id;
        let requester = requester.to_owned();
        let title = title.to_owned();
        async move {
            media_requests::ActiveModel {
                target_kind: Set("movie".into()),
                tmdb_id: Set(Some(603)),
                title: Set(title),
                library_id: Set(library_id),
                root_folder_id: Set(Some(root_id)),
                quality_profile_id: Set(Some(profile_id)),
                requester_id: Set(Some(requester)),
                requester_name: Set("Requester".into()),
                state: Set("pending".into()),
                created_at: Set(db::now()),
                updated_at: Set(db::now()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap()
            .id
        }
    };

    let executor = ApiToolExecutor::new(state.clone());
    let denied_id = insert_request("other-user", "Denied Movie").await;
    let denied = executor
        .execute(
            "deny_request",
            json!({ "id": denied_id, "reason": "not wanted" }),
            &caller(&["requests:approve"]),
        )
        .await
        .unwrap();
    assert_eq!(denied["state"], "denied");
    assert_eq!(denied["denyReason"], "not wanted");

    let cancelled_id = insert_request("user-1", "Cancelled Movie").await;
    let cancelled = executor
        .execute(
            "cancel_request",
            json!({ "id": cancelled_id }),
            &caller(&["requests:create"]),
        )
        .await
        .unwrap();
    assert_eq!(cancelled["state"], "cancelled");

    let approved_id = insert_request("other-user", "The Matrix").await;
    let approved = executor
        .execute(
            "approve_request",
            json!({ "id": approved_id }),
            &caller(&["requests:approve", "library:add"]),
        )
        .await
        .unwrap();
    assert_eq!(approved["state"], "fulfilled");
    assert!(approved["movieId"].as_i64().is_some());

    let events = db::events::list(&state.db).await.unwrap();
    let denied_event = events
        .iter()
        .find(|event| event.kind == "request.denied")
        .expect("request.denied event");
    assert_eq!(denied_event.payload["requestId"], json!(denied_id));
    assert_eq!(denied_event.payload["state"], "denied");
    assert_eq!(denied_event.payload["reason"], "not wanted");
    assert_eq!(denied_event.actor, "user-1");
    assert_eq!(
        denied_event.dedupe_key,
        Some(format!("request:{denied_id}"))
    );

    let approved_event = events
        .iter()
        .find(|event| event.kind == "request.approved")
        .expect("request.approved event");
    assert_eq!(approved_event.payload["requestId"], json!(approved_id));
    assert_eq!(approved_event.payload["state"], "approved");
    assert_eq!(approved_event.payload["selfApproval"], false);
    assert_eq!(approved_event.actor, "user-1");
    assert_eq!(
        approved_event.dedupe_key,
        Some(format!("request:{approved_id}"))
    );
    assert!(events.iter().any(|event| event.kind == "movie.added"));
    assert!(events.iter().all(|event| event.kind != "request.cancelled"));

    assert_eq!(
        executor
            .execute(
                "deny_request",
                json!({ "id": denied_id }),
                &caller(&["requests:create"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
    assert!(matches!(
        executor
            .execute(
                "cancel_request",
                json!({ "id": cancelled_id }),
                &caller(&["requests:create"])
            )
            .await,
        Err(ToolError::Failed(_))
    ));
    assert!(matches!(
        executor
            .execute("deny_request", json!({}), &caller(&["requests:approve"]))
            .await,
        Err(ToolError::InvalidArguments(_))
    ));
}

#[tokio::test]
async fn blocklist_collection_library_and_subtitle_tools_run_and_check_permissions() {
    let (state, _dir) = state().await;
    let movie_id = seed_movie(&state).await;
    let (show_id, _episode_id) = seed_show_with_episode(&state, 1001, "Subtitle Show").await;
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let db = state.db.clone();
    let executor = ApiToolExecutor::new(state);

    let entry = blocklist::ActiveModel {
        movie_id: Set(Some(movie_id)),
        show_id: Set(None),
        release_title: Set("Bad.Release".into()),
        release_title_normalized: Set("bad release".into()),
        indexer_id: Set(None),
        reason: Set("failed".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let listed = executor
        .execute("list_blocklist", json!({}), &caller(&["queue:manage"]))
        .await
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], entry.id);
    assert_eq!(listed[0]["releaseTitle"], "Bad.Release");
    assert_eq!(
        executor
            .execute(
                "remove_blocklist_item",
                json!({ "id": entry.id }),
                &caller(&["queue:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute(
                "remove_blocklist_item",
                json!({ "id": entry.id }),
                &caller(&["queue:manage"])
            )
            .await
            .unwrap(),
        Value::Null
    );
    assert!(
        db::downloads::find_blocklist(&db, entry.id)
            .await
            .unwrap()
            .is_none()
    );

    let collection = collections::ActiveModel {
        tmdb_id: Set(2344),
        title: Set("The Matrix Collection".into()),
        sort_title: Set("matrix collection".into()),
        monitored: Set(false),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let listed = executor
        .execute("list_collections", json!({}), &caller(&["library:read"]))
        .await
        .unwrap();
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == collection.id)
    );
    assert!(matches!(
        validate_arguments("update_collection", &json!({ "id": collection.id })),
        Err(ToolError::InvalidArguments(_))
    ));
    let updated = executor
        .execute(
            "update_collection",
            json!({
                "id": collection.id,
                "monitored": false,
                "minimumAvailability": "inCinemas",
            }),
            &caller(&["library:edit"]),
        )
        .await
        .unwrap();
    assert_eq!(updated["minimumAvailability"], "inCinemas");
    assert_eq!(
        executor
            .execute(
                "update_collection",
                json!({ "id": collection.id, "monitored": false }),
                &caller(&["library:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );

    let libraries = executor
        .execute("list_libraries", json!({}), &caller(&["settings:read"]))
        .await
        .unwrap();
    assert!(
        libraries
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == library_id)
    );
    assert_eq!(
        executor
            .execute("list_libraries", json!({}), &caller(&["library:read"]))
            .await,
        Err(ToolError::Forbidden)
    );

    let manager = caller(&["subtitles:manage"]);
    let scanned = executor
        .execute("scan_movie_subtitles", json!({ "id": movie_id }), &manager)
        .await
        .unwrap();
    assert!(scanned["subtitles"].is_array());
    let scanned = executor
        .execute("scan_show_subtitles", json!({ "id": show_id }), &manager)
        .await
        .unwrap();
    assert!(scanned["subtitles"].is_array());
    assert_eq!(
        executor
            .execute(
                "search_movie_subtitles",
                json!({
                    "movieId": movie_id,
                    "fileId": 999,
                    "language": "en",
                    "kind": "hi",
                }),
                &manager,
            )
            .await,
        Err(ToolError::NotFound)
    );
    assert_eq!(
        executor
            .execute(
                "search_episode_subtitles",
                json!({ "showId": show_id, "fileId": 999 }),
                &manager,
            )
            .await,
        Err(ToolError::NotFound)
    );
    assert_eq!(
        executor
            .execute(
                "download_movie_subtitle",
                json!({
                    "movieId": movie_id,
                    "fileId": 999,
                    "providerId": "p1",
                    "language": "en",
                    "kind": "normal",
                }),
                &manager,
            )
            .await,
        Err(ToolError::NotFound)
    );
    assert_eq!(
        executor
            .execute(
                "download_episode_subtitle",
                json!({
                    "showId": show_id,
                    "fileId": 999,
                    "providerId": "p1",
                    "language": "en",
                    "kind": "normal",
                }),
                &manager,
            )
            .await,
        Err(ToolError::NotFound)
    );
    for bad in [
        json!({ "movieId": movie_id, "fileId": 1, "providerId": "", "language": "en", "kind": "normal" }),
        json!({ "movieId": movie_id, "fileId": 1, "providerId": "p1", "language": "", "kind": "normal" }),
    ] {
        assert!(
            matches!(
                validate_arguments("download_movie_subtitle", &bad),
                Err(ToolError::InvalidArguments(_))
            ),
            "{bad}"
        );
    }
    assert_eq!(
        executor
            .execute(
                "scan_movie_subtitles",
                json!({ "id": movie_id }),
                &caller(&["library:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
    assert_eq!(
        executor
            .execute(
                "search_season_releases",
                json!({ "showId": show_id, "seasonNumber": 1 }),
                &caller(&["library:read"])
            )
            .await,
        Err(ToolError::Forbidden)
    );
}

async fn add_event_rule(state: &AppState, event_kind: &str) {
    db::ai_rules::create(
        &state.db,
        "user-1",
        db::ai_rules::Values {
            name: format!("Watch {event_kind}"),
            enabled: true,
            event_kind: event_kind.to_owned(),
            schedule: None,
            next_run_at: None,
            filters: json!({}),
            prompt_template: "Event {{kind}}".into(),
            provider_id: None,
            tools: Vec::new(),
            auto_approve: Vec::new(),
            debounce_seconds: 0,
            cooldown_seconds: 0,
            max_runs_per_hour: 60,
            max_tokens_per_day: 100_000,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn agent_tagged_tool_events_do_not_queue_rule_runs() {
    let server = MockServer::start().await;
    for (endpoint, body) in [
        ("/3/tv/1001", TMDB_TV),
        ("/3/tv/1001/season/1", TMDB_TV_S1),
        ("/3/tv/1001/season/2", TMDB_TV_S2),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(json_response(body, 200))
            .mount(&server)
            .await;
    }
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
    db::testing::insert_user(&state.db, "user-1").await;
    db::testing::insert_user(&state.db, "requester").await;
    for kind in [
        "show.added",
        "show.requested",
        "request.approved",
        "request.denied",
    ] {
        add_event_rule(&state, kind).await;
    }
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    let movies_dir = dir.path().join("movies-agent");
    std::fs::create_dir_all(&movies_dir).unwrap();
    let movie_root = root_folders::ActiveModel {
        path: Set(movies_dir.to_string_lossy().into_owned()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let (movie_id, _) = seed_movie_with_profile(&state, 603, "The Matrix", movie_root.id).await;
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("movie profile");
    let movie_root_id = db::movies::find(&state.db, movie_id)
        .await
        .unwrap()
        .unwrap()
        .model
        .root_folder_id;
    let insert_request = |tmdb_id: i32, title: &str| {
        let db = state.db.clone();
        let root_id = movie_root_id;
        let profile_id = profile.id;
        let title = title.to_owned();
        async move {
            media_requests::ActiveModel {
                target_kind: Set("movie".into()),
                tmdb_id: Set(Some(tmdb_id)),
                title: Set(title),
                library_id: Set(library_id),
                root_folder_id: Set(Some(root_id)),
                quality_profile_id: Set(Some(profile_id)),
                requester_id: Set(Some("requester".into())),
                requester_name: Set("User".into()),
                state: Set("pending".into()),
                created_at: Set(db::now()),
                updated_at: Set(db::now()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap()
            .id
        }
    };
    let deny_id = insert_request(604, "Denied Movie").await;
    let approve_id = insert_request(603, "The Matrix").await;
    let shows_dir = dir.path().join("shows-agent");
    std::fs::create_dir_all(&shows_dir).unwrap();
    let show_root = root_folders::ActiveModel {
        path: Set(shows_dir.to_string_lossy().into_owned()),
        media_kind: Set("show".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let check = state.clone();
    let executor = ApiToolExecutor::new(state);
    let agent = |permissions: &[&str]| caller(permissions).with_agent("assistant");

    executor
        .execute(
            "request_media",
            json!({ "targetKind": "show", "tmdbId": 1001, "rootFolderId": show_root.id }),
            &agent(&["requests:create"]),
        )
        .await
        .unwrap();
    executor
        .execute(
            "add_show",
            json!({ "tmdbId": 1001, "rootFolderId": show_root.id }),
            &agent(&["library:add"]),
        )
        .await
        .unwrap();
    executor
        .execute(
            "deny_request",
            json!({ "id": deny_id, "reason": "no" }),
            &agent(&["requests:approve"]),
        )
        .await
        .unwrap();
    executor
        .execute(
            "approve_request",
            json!({ "id": approve_id }),
            &agent(&["requests:approve", "library:add"]),
        )
        .await
        .unwrap();

    let events = db::events::list(&check.db).await.unwrap();
    for kind in [
        "show.added",
        "show.requested",
        "request.approved",
        "request.denied",
    ] {
        let event = events
            .iter()
            .find(|event| event.kind == kind)
            .unwrap_or_else(|| panic!("missing {kind} event: {events:?}"));
        assert_eq!(event.actor, "agent:assistant", "{kind}: {event:?}");
    }
    assert!(
        db::ai_rules::list_pending_runs(&check.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agent_tagged_subtitle_download_does_not_queue_rule_runs() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .and(query_param("languages", "en"))
        .respond_with(json_response(OS_SEARCH, 200))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_response(OS_LOGIN, 200))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/download"))
        .and(body_json(json!({ "file_id": 90001 })))
        .respond_with(json_response(
            &OS_DOWNLOAD.replace("{{base}}", &server.uri()),
            200,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/files/90001/The.Matrix.1999.1080p.BluRay.x264-GROUP.srt",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(OS_SUBTITLE_FILE))
        .mount(&server)
        .await;
    let (mut state, dir) = state().await;
    state.opensubtitles_base_url = server.uri();
    state.subtitles_min_delay = Duration::ZERO;
    db::testing::insert_user(&state.db, "user-1").await;
    add_event_rule(&state, "subtitle.downloaded").await;
    db::settings::set_i64(&state.db, "subtitles.minimum_score", 40)
        .await
        .unwrap();
    db::settings::set_bool(&state.db, "subtitles.exclude_machine_translated", false)
        .await
        .unwrap();
    for (key, value) in [
        ("subtitles.opensubtitles.api_key", "key-123"),
        ("subtitles.opensubtitles.username", "neo"),
        ("subtitles.opensubtitles.password", "pw"),
    ] {
        db::settings::set_secret(
            &state.db,
            &state.secrets,
            key,
            &db::secret::Secret::new(value),
        )
        .await
        .unwrap();
    }
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    let movies_dir = dir.path().join("movies-subtitle-agent");
    let movie_dir = movies_dir.join("The Matrix (1999)");
    std::fs::create_dir_all(&movie_dir).unwrap();
    std::fs::write(movie_dir.join("Matrix.mkv"), b"video").unwrap();
    let root = root_folders::ActiveModel {
        path: Set(movies_dir.to_string_lossy().into_owned()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let profile = db::profiles::list_for_kind(&state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("movie profile");
    let movie = db::movies::create(
        &state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 603,
                imdb_id: Some("tt0133093".into()),
                title: "The Matrix".into(),
                original_title: None,
                original_language: Some("en".into()),
                sort_title: "matrix".into(),
                year: 1999,
                overview: None,
                runtime: Some(136),
                status: "released".into(),
                in_cinemas: None,
                digital_release: Some("1999-03-31".into()),
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: root.id,
            folder_name: "The Matrix (1999)".into(),
            monitored: true,
            minimum_availability: "released".into(),
        },
        &[profile.id],
        &[],
    )
    .await
    .unwrap();
    let file = movie_files::ActiveModel {
        movie_id: Set(movie.model.id),
        relative_path: Set("Matrix.mkv".into()),
        size: Set(5),
        quality_id: Set(7),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let check = state.clone();
    let executor = ApiToolExecutor::new(state);
    let downloaded = executor
        .execute(
            "download_movie_subtitle",
            json!({
                "movieId": movie.model.id,
                "fileId": file.id,
                "providerId": "90001",
                "language": "en",
                "kind": "normal"
            }),
            &caller(&["subtitles:manage"]).with_agent("assistant"),
        )
        .await
        .unwrap();
    assert_eq!(downloaded["language"], "en");
    let events = db::events::list(&check.db).await.unwrap();
    let event = events
        .iter()
        .find(|event| event.kind == "subtitle.downloaded")
        .expect("subtitle.downloaded event");
    assert_eq!(event.actor, "agent:assistant");
    assert_eq!(event.payload["libraryId"], json!(library_id));
    assert!(
        db::ai_rules::list_pending_runs(&check.db)
            .await
            .unwrap()
            .is_empty()
    );
}
