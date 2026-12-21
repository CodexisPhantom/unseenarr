//! Tool catalog and its in-process API executor (ADR 0015).

use api::access::{Access, Caller};
use api::tools::{ApiToolExecutor, catalog_for};
use api::{AppState, routes};
use axum::http::Method;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{movies, root_folders};
use serde_json::json;
use tempfile::TempDir;
use tools::{ToolError, ToolExecutor};
use unseenarr_core::permission::EffectivePermissions;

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

async fn seed_movie(state: &AppState) -> i32 {
    let library_id = db::libraries::default_id(&state.db)
        .await
        .unwrap()
        .expect("default library");
    let root = root_folders::ActiveModel {
        path: Set("/movies-tools-test".into()),
        media_kind: Set("movie".into()),
        library_id: Set(library_id),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let movie = movies::ActiveModel {
        tmdb_id: Set(603),
        title: Set("The Matrix".into()),
        sort_title: Set("matrix".into()),
        year: Set(1999),
        status: Set("released".into()),
        genres: Set(json!([])),
        root_folder_id: Set(root.id),
        folder_name: Set("The Matrix (1999)".into()),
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

#[test]
fn every_tool_matches_its_backing_route_and_permission() {
    let api_routes = routes();
    let entries = api_routes.entries();
    for tool in tools::catalog().tools() {
        let (method, path) = match tool.name {
            "list_movies" => (Method::GET, "/api/v1/movies"),
            "get_movie" => (Method::GET, "/api/v1/movies/{id}"),
            "get_health" => (Method::GET, "/api/v1/health"),
            other => panic!("tool `{other}` has no backing route in this test"),
        };
        let entry = entries
            .iter()
            .find(|entry| entry.method == method && entry.path == path)
            .unwrap_or_else(|| panic!("no route {method} {path} for tool {}", tool.name));
        let route_permission = match entry.access {
            Some(Access::Permission(permission)) => Some(permission),
            Some(Access::Public | Access::Authenticated) => None,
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
