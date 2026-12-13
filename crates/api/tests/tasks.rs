//! Integration tests for the scheduler and the task API (issue #67).

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use api::scheduler::{Interval, Scheduler, Task, TaskHandler};
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

fn handler<F, Fut>(f: F) -> TaskHandler
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<u64>, String>> + Send + 'static,
{
    Arc::new(move || Box::pin(f()))
}

async fn temp_state() -> (AppState, TempDir) {
    let (db, dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    (state, dir)
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn owner_cookie(router: &Router) -> String {
    let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/setup")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|cookie| cookie.contains("session_token="))
        .map(|cookie| cookie.split(';').next().unwrap().to_owned())
        .expect("setup sets a session cookie")
}

async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_status(
    state: &AppState,
    name: &str,
    status: &str,
) -> db::entities::scheduled_tasks::Model {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(row) = db::tasks::find(&state.db, name).await.unwrap()
            && row.last_status.as_deref() == Some(status)
        {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {name} to report {status}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_second_task_runs_repeatedly_without_overlapping() {
    let (state, _dir) = temp_state().await;
    let active = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let runs = Arc::new(AtomicUsize::new(0));
    let task = Task::new(
        "test.loop",
        Interval::Fixed(1),
        handler({
            let active = active.clone();
            let most = most.clone();
            let runs = runs.clone();
            move || {
                let active = active.clone();
                let most = most.clone();
                let runs = runs.clone();
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(current, Ordering::SeqCst);
                    runs.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(None)
                }
            }
        }),
    );

    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();

    wait_until("two runs", || runs.load(Ordering::SeqCst) >= 2).await;
    assert_eq!(most.load(Ordering::SeqCst), 1, "runs overlapped");
    let row = wait_for_status(&state, "test.loop", "ok").await;
    assert_eq!(row.last_error, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_task_is_failed_and_runs_again() {
    let (state, _dir) = temp_state().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let task = Task::new(
        "test.panic",
        Interval::Fixed(1),
        handler({
            let runs = runs.clone();
            move || {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    panic!("boom");
                    #[allow(unreachable_code)]
                    Ok(None)
                }
            }
        }),
    );

    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();

    wait_until("two runs", || runs.load(Ordering::SeqCst) >= 2).await;
    let row = wait_for_status(&state, "test.panic", "failed").await;
    assert!(
        row.last_error
            .as_deref()
            .is_some_and(|error| error.contains("panicked")),
        "last_error = {:?}",
        row.last_error
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_returns_at_once_and_rejects_an_overlap() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.slow",
        Interval::Fixed(3600),
        handler(|| async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(None)
        }),
    );
    // No spawn: the test triggers the run itself, the loop would hold the lock.
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler);
    let router = router(state);
    let cookie = owner_cookie(&router).await;

    let (status, body) = send(
        &router,
        Method::POST,
        "/api/v1/tasks/test.slow/run",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["name"], "test.slow");
    assert_eq!(body["lastStatus"], "running", "{body}");
    assert!(
        body["lastRunAt"].as_str().is_some_and(|at| !at.is_empty()),
        "{body}"
    );
    assert!(body["lastError"].is_null(), "{body}");

    let (status, body) = send(
        &router,
        Method::POST,
        "/api/v1/tasks/test.slow/run",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "task_running");

    let (status, body) = send(&router, Method::GET, "/api/v1/tasks", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["name"], "test.slow");
}

#[tokio::test]
async fn the_built_in_tasks_are_registered() {
    let (state, _dir) = temp_state().await;
    let scheduler = Scheduler::new(state.clone()).await.unwrap();
    assert_eq!(
        scheduler.names(),
        vec![
            "downloads.poll",
            "metadata.refresh",
            "rss.sync",
            "subtitles.search",
            "backups.create",
            "notifications.deliver",
            "trash.sync",
            "recycle_bin.cleanup",
            "movies.missing_search",
            "library.disk_scan",
            "requests.expire"
        ]
    );
    let rows = db::tasks::list(&state.db).await.unwrap();
    assert_eq!(rows.len(), 11);
    assert_eq!(rows[0].name, "backups.create");
    assert_eq!(rows[1].name, "downloads.poll");
    assert_eq!(rows[2].name, "library.disk_scan");
    assert_eq!(rows[3].name, "metadata.refresh");
    assert_eq!(rows[4].name, "movies.missing_search");
    assert_eq!(rows[5].name, "notifications.deliver");
    assert_eq!(rows[6].name, "recycle_bin.cleanup");
    assert_eq!(rows[7].name, "requests.expire");
    assert_eq!(rows[8].name, "rss.sync");
    assert_eq!(rows[9].name, "subtitles.search");
    assert_eq!(rows[10].name, "trash.sync");
    assert!(rows[0].interval_seconds >= 3600);
    assert_eq!(rows[2].interval_seconds, 86400);
    assert!(rows[3].interval_seconds >= 3600);
    assert!(rows[4].interval_seconds >= 3600);
    assert_eq!(rows[6].interval_seconds, 86400);
    assert_eq!(rows[7].interval_seconds, 86400);
    assert_eq!(rows[8].interval_seconds, 1800);
    assert!(rows[10].interval_seconds >= 3600);
}
