//! Tool catalog and its in-process API executor (ADR 0015).

use std::collections::BTreeSet;

use api::access::{Access, Caller};
use api::tools::{ApiToolExecutor, backing_route, catalog_for};
use api::{AppState, routes};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{movies, role_permissions, roles, root_folders, user_roles};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tools::{ToolError, ToolExecutor};
use unseenarr_core::permission::{EffectivePermissions, LibraryScope, Permission};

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
        let (method, path) = backing_route(tool.name)
            .unwrap_or_else(|| panic!("tool `{}` has no backing route", tool.name));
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
