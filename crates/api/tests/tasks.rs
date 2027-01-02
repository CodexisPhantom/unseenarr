//! Integration tests for the scheduler and the task API (issue #67).

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use api::scheduler::{Interval, Scheduler, Task, TaskHandler, TriggerError};
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ConnectionTrait, Statement};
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
async fn registration_recovers_stale_running_rows() {
    let (state, _dir) = temp_state().await;
    db::tasks::upsert(&state.db, "test.stale", 60)
        .await
        .unwrap();
    db::tasks::mark_running(&state.db, "test.stale", "2026-01-01T00:00:00.000Z")
        .await
        .unwrap();
    db::tasks::upsert(&state.db, "test.orphan", 60)
        .await
        .unwrap();
    db::tasks::mark_running(&state.db, "test.orphan", "2026-01-01T01:00:00.000Z")
        .await
        .unwrap();
    db::tasks::upsert(&state.db, "test.finished", 60)
        .await
        .unwrap();
    db::tasks::mark_finished(&state.db, "test.finished", "ok", None)
        .await
        .unwrap();

    let task = Task::new(
        "test.stale",
        Interval::Fixed(3600),
        handler(|| async { Ok(None) }),
    );
    let _scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();

    let stale = db::tasks::find(&state.db, "test.stale")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stale.last_status.as_deref(), Some("failed"));
    assert_eq!(
        stale.last_error.as_deref(),
        Some("Interrupted by a restart.")
    );
    assert_eq!(
        stale.last_run_at.as_deref(),
        Some("2026-01-01T00:00:00.000Z")
    );
    let orphan = db::tasks::find(&state.db, "test.orphan")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(orphan.last_status.as_deref(), Some("failed"));
    let finished = db::tasks::find(&state.db, "test.finished")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished.last_status.as_deref(), Some("ok"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_database_interval_does_not_schedule_runs() {
    let (state, _dir) = temp_state().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let task = Task::new(
        "test.db_interval",
        Interval::Fixed(1),
        handler({
            let runs = runs.clone();
            move || {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                }
            }
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    // A stale or edited column value must not change when the task runs. The
    // loop resolves the 1 second task interval and overwrites this value.
    db::tasks::set_interval(&state.db, "test.db_interval", 3600)
        .await
        .unwrap();

    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();

    wait_until("two runs", || runs.load(Ordering::SeqCst) >= 2).await;
    let row = wait_for_status(&state, "test.db_interval", "ok").await;
    assert_eq!(row.interval_seconds, 1);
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
            "ai.rules",
            "trash.sync",
            "definitions.sync",
            "indexer_sync.sync",
            "cross_seed.scan",
            "recycle_bin.cleanup",
            "movies.missing_search",
            "library.disk_scan",
            "requests.expire",
            "logs.prune",
            "audit_log.prune",
            "history.prune",
            "indexer_history.prune",
            "ai.chats.prune",
            "ai.rule_runs.prune",
            "events.prune"
        ]
    );
    let rows = db::tasks::list(&state.db).await.unwrap();
    assert_eq!(rows.len(), 22);
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "ai.chats.prune",
            "ai.rule_runs.prune",
            "ai.rules",
            "audit_log.prune",
            "backups.create",
            "cross_seed.scan",
            "definitions.sync",
            "downloads.poll",
            "events.prune",
            "history.prune",
            "indexer_history.prune",
            "indexer_sync.sync",
            "library.disk_scan",
            "logs.prune",
            "metadata.refresh",
            "movies.missing_search",
            "notifications.deliver",
            "recycle_bin.cleanup",
            "requests.expire",
            "rss.sync",
            "subtitles.search",
            "trash.sync",
        ]
    );
    let interval_of = |name: &str| {
        rows.iter()
            .find(|row| row.name == name)
            .unwrap()
            .interval_seconds
    };
    assert!(interval_of("backups.create") >= 3600);
    assert_eq!(interval_of("library.disk_scan"), 86400);
    assert_eq!(interval_of("logs.prune"), 86400);
    assert_eq!(interval_of("audit_log.prune"), 86400);
    assert_eq!(interval_of("history.prune"), 86400);
    assert_eq!(interval_of("indexer_history.prune"), 86400);
    assert_eq!(interval_of("ai.chats.prune"), 86400);
    assert_eq!(interval_of("events.prune"), 86400);
    assert_eq!(interval_of("ai.rule_runs.prune"), 86400);
    assert!(interval_of("metadata.refresh") >= 3600);
    assert!(interval_of("movies.missing_search") >= 3600);
    assert_eq!(interval_of("ai.rules"), 5);
    assert_eq!(interval_of("notifications.deliver"), 15);
    assert_eq!(interval_of("recycle_bin.cleanup"), 86400);
    assert_eq!(interval_of("requests.expire"), 86400);
    assert_eq!(interval_of("rss.sync"), 1800);
    assert!(interval_of("trash.sync") >= 3600);
    assert_eq!(interval_of("definitions.sync"), 86400);
    assert_eq!(interval_of("indexer_sync.sync"), 3600);
    assert_eq!(interval_of("cross_seed.scan"), 21_600);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_settings_change_wakes_the_running_scheduler() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.rss_interval",
        Interval::Setting {
            key: api::rss::RSS_SYNC_KEY,
            unit_seconds: 60,
            default_seconds: 30,
            max_seconds: None,
        },
        handler(|| async { Ok(None) }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    let router = router(state.clone());
    let cookie = owner_cookie(&router).await;
    scheduler.spawn();

    wait_for_status(&state, "test.rss_interval", "ok").await;
    let row = db::tasks::find(&state.db, "test.rss_interval")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 1800);

    let body = json!({ "rssSyncIntervalMinutes": 5 });
    let (status, reply) = send(
        &router,
        Method::PUT,
        "/api/v1/settings/tasks",
        Some(&cookie),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row = db::tasks::find(&state.db, "test.rss_interval")
            .await
            .unwrap()
            .unwrap();
        if row.interval_seconds == 300 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the running scheduler did not apply the new interval: {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .expect("shutdown wakes the sleeping loop promptly");
}

#[tokio::test]
async fn the_notification_delivery_interval_setting_applies() {
    let (state, _dir) = temp_state().await;
    db::settings::set_i64(&state.db, api::notifications::DELIVERY_INTERVAL_KEY, 60)
        .await
        .unwrap();
    let _scheduler = Scheduler::new(state.clone()).await.unwrap();
    let row = db::tasks::find(&state.db, "notifications.deliver")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 60);
}

#[tokio::test]
async fn the_notification_delivery_interval_is_capped_at_one_day() {
    let (state, _dir) = temp_state().await;
    db::settings::set_i64(
        &state.db,
        api::notifications::DELIVERY_INTERVAL_KEY,
        i64::MAX,
    )
    .await
    .unwrap();
    let _scheduler = Scheduler::new(state.clone()).await.unwrap();
    let row = db::tasks::find(&state.db, "notifications.deliver")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 86_400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_interrupts_a_loop_run_in_flight_and_records_it_failed() {
    let (state, _dir) = temp_state().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let task = Task::new(
        "test.shutdown_loop",
        Interval::Fixed(3600),
        handler({
            let runs = runs.clone();
            move || {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    // Far longer than the test: only shutdown ends this run.
                    tokio::time::sleep(Duration::from_secs(60)).await;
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
    wait_for_status(&state, "test.shutdown_loop", "running").await;

    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .expect("shutdown drains the interrupted run promptly");

    let row = db::tasks::find(&state.db, "test.shutdown_loop")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("failed"));
    assert_eq!(row.last_error.as_deref(), Some("Interrupted by shutdown."));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the loop ran again");
    assert!(
        db::events::list(&state.db)
            .await
            .unwrap()
            .iter()
            .all(|event| event.kind != "task.failed"),
        "a shutdown interruption must not emit task.failed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_interrupts_a_triggered_run_and_rejects_new_triggers() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.shutdown_trigger",
        Interval::Fixed(3600),
        handler(|| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(None)
        }),
    );
    // No spawn: the test triggers the run itself.
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.trigger("test.shutdown_trigger").await.unwrap();
    wait_for_status(&state, "test.shutdown_trigger", "running").await;

    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .expect("shutdown drains the interrupted run promptly");

    let row = db::tasks::find(&state.db, "test.shutdown_trigger")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("failed"));
    assert_eq!(row.last_error.as_deref(), Some("Interrupted by shutdown."));
    assert_eq!(
        scheduler.trigger("test.shutdown_trigger").await,
        Err(TriggerError::ShuttingDown)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_during_shutdown_returns_503() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.shutdown_http",
        Interval::Fixed(3600),
        handler(|| async { Ok(None) }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler);
    let router = router(state.clone());
    let cookie = owner_cookie(&router).await;

    state.shutdown.cancel();
    let (status, body) = send(
        &router,
        Method::POST,
        "/api/v1/tasks/test.shutdown_http/run",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "shutting_down");

    // A name that was never a task is still a 404, not a 503: shutdown
    // does not turn an unknown task into a known one.
    let (status, body) = send(
        &router,
        Method::POST,
        "/api/v1/tasks/test.no_such_task/run",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_wakes_a_sleeping_loop_without_failing_its_last_run() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.shutdown_sleep",
        Interval::Fixed(3600),
        handler(|| async { Ok(None) }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();
    wait_for_status(&state, "test.shutdown_sleep", "ok").await;

    // The loop is sleeping for an hour; shutdown must wake it, not wait.
    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .expect("shutdown wakes the sleeping loop promptly");

    let row = db::tasks::find(&state.db, "test.shutdown_sleep")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("ok"));
    assert_eq!(row.last_error, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_that_panics_when_built_fails_the_run_and_the_loop_continues() {
    let (state, _dir) = temp_state().await;
    let builds = Arc::new(AtomicUsize::new(0));
    let counter = builds.clone();
    // Panics when the future is built, not when it runs: building it
    // inside the spawned run keeps the panic a recorded failure instead
    // of ending the loop.
    let panicking: TaskHandler = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        panic!("boom while building the run")
    });
    let task = Task::new("test.panicking_build", Interval::Fixed(1), panicking);
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();

    let row = wait_for_status(&state, "test.panicking_build", "failed").await;
    let error = row.last_error.unwrap_or_default();
    assert!(error.contains("task panicked"), "unexpected error: {error}");

    // The loop runs the task again after the interval instead of dying.
    wait_until("the loop to build a second run", || {
        builds.load(Ordering::SeqCst) >= 2
    })
    .await;

    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .expect("shutdown drains the loop promptly");
    let row = db::tasks::find(&state.db, "test.panicking_build")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("failed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_shutdown_calls_both_wait_for_the_drain() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.concurrent_shutdown",
        Interval::Fixed(3600),
        handler(|| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(None)
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();
    wait_for_status(&state, "test.concurrent_shutdown", "running").await;

    let first = {
        let scheduler = scheduler.clone();
        tokio::spawn(async move { scheduler.shutdown().await })
    };
    let second = {
        let scheduler = scheduler.clone();
        tokio::spawn(async move { scheduler.shutdown().await })
    };
    tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("second shutdown call drains promptly")
        .unwrap();
    // The second call returning must mean the drain is done, not that it
    // found an empty handle set while the first caller was still working.
    let row = db::tasks::find(&state.db, "test.concurrent_shutdown")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("failed"));
    assert_eq!(row.last_error.as_deref(), Some("Interrupted by shutdown."));
    first.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_with_a_tiny_grace_aborts_and_marks_the_run_failed() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.tiny_grace",
        Interval::Fixed(3600),
        handler(|| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(None)
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();
    wait_for_status(&state, "test.tiny_grace", "running").await;

    // A grace too small for the interrupted run to record its own result
    // forces the abort path; the sweep then owns the row. The sweep uses
    // the shutdown wording, so the outcome is the same either way.
    tokio::time::timeout(
        Duration::from_secs(5),
        scheduler.shutdown_with_grace(Duration::from_millis(1)),
    )
    .await
    .expect("shutdown returns despite the tiny grace");

    let row = db::tasks::find(&state.db, "test.tiny_grace")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_status.as_deref(), Some("failed"));
    assert_eq!(row.last_error.as_deref(), Some("Interrupted by shutdown."));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_run_now_triggers_keep_working() {
    let (state, _dir) = temp_state().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    let task = Task::new(
        "test.repeat_trigger",
        Interval::Fixed(3600),
        handler(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());

    // Each trigger reaps the handles of runs that already finished; none
    // of them may disturb the run it just spawned or the ones after it.
    // The per-task lock is released just after the row is marked `ok`,
    // so a trigger can still meet `Running` for a moment and retries.
    for expected in 1..=10usize {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match scheduler.trigger("test.repeat_trigger").await {
                Ok(()) => break,
                Err(TriggerError::Running) => {
                    assert!(Instant::now() < deadline, "trigger stayed Running");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("trigger failed: {error:?}"),
            }
        }
        wait_for_status(&state, "test.repeat_trigger", "ok").await;
        assert_eq!(runs.load(Ordering::SeqCst), expected);
    }
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reschedule_does_not_postpone_an_unchanged_interval() {
    let (state, _dir) = temp_state().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let task = Task::new(
        "test.unchanged_interval",
        Interval::Setting {
            key: "tasks.test_unchanged_interval",
            unit_seconds: 1,
            default_seconds: 2,
            max_seconds: None,
        },
        handler({
            let runs = runs.clone();
            move || {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                }
            }
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    scheduler.spawn();

    // Saves arrive more often than the interval, as they do when a person
    // edits several settings in a row.
    wait_until("a second run", || {
        scheduler.reschedule();
        runs.load(Ordering::SeqCst) >= 2
    })
    .await;
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_a_paused_task_reports_skipped_and_keeps_the_pause() {
    let (state, _dir) = temp_state().await;
    let scheduler = Scheduler::new(state.clone()).await.unwrap();
    let state = state.with_scheduler(scheduler);
    let router = router(state.clone());
    let cookie = owner_cookie(&router).await;
    db::settings::set_bool(&state.db, "automation.paused", true)
        .await
        .unwrap();

    for name in ["movies.missing_search", "rss.sync"] {
        let (status, body) = send(
            &router,
            Method::POST,
            &format!("/api/v1/tasks/{name}/run"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{name}: {body}");
        let row = wait_for_status(&state, name, "skipped").await;
        assert!(
            row.last_error
                .as_deref()
                .is_some_and(|message| message.contains("paused")),
            "{name}: {:?}",
            row.last_error
        );
    }

    let (status, body) = send(&router, Method::GET, "/api/v1/tasks", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for name in ["movies.missing_search", "rss.sync"] {
        let task = body
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["name"] == name)
            .unwrap();
        assert_eq!(task["lastStatus"], "skipped", "{task}");
        assert!(
            task["lastError"]
                .as_str()
                .unwrap_or_default()
                .contains("paused"),
            "{task}"
        );
    }
    assert_eq!(
        db::settings::get_bool(&state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reschedule_during_a_run_resolves_the_interval_once() {
    let (state, _dir) = temp_state().await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let task = Task::new(
        "test.reschedule_once",
        Interval::Setting {
            key: "tasks.test_reschedule_once",
            unit_seconds: 1,
            default_seconds: 3600,
            max_seconds: None,
        },
        handler({
            let started = started.clone();
            let release = release.clone();
            move || {
                let started = started.clone();
                let release = release.clone();
                async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(None)
                }
            }
        }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    state
        .db
        .execute_unprepared(
            "CREATE TABLE interval_writes (task text); \
             CREATE TRIGGER count_interval_writes AFTER UPDATE OF interval_seconds \
             ON scheduled_tasks BEGIN INSERT INTO interval_writes (task) VALUES (NEW.name); END;",
        )
        .await
        .unwrap();
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();

    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("the task started");
    db::settings::set_i64(&state.db, "tasks.test_reschedule_once", 2)
        .await
        .unwrap();
    scheduler.reschedule();
    release.notify_one();

    let writes = || async {
        let row = state
            .db
            .query_one_raw(Statement::from_string(
                state.db.get_database_backend(),
                "SELECT COUNT(*) AS count FROM interval_writes".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        let count: i64 = row.try_get("", "count").unwrap();
        count
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while writes().await == 0 {
        assert!(Instant::now() < deadline, "the interval was not resolved");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(writes().await, 1, "a pending reschedule resolved twice");
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_task_emits_a_task_failed_event() {
    let (state, _dir) = temp_state().await;
    let task = Task::new(
        "test.fail_event",
        Interval::Fixed(3600),
        handler(|| async { Err("boom".to_owned()) }),
    );
    let scheduler = Scheduler::with_tasks(state.clone(), vec![task])
        .await
        .unwrap();
    scheduler.trigger("test.fail_event").await.unwrap();
    let row = wait_for_status(&state, "test.fail_event", "failed").await;
    assert_eq!(row.last_error.as_deref(), Some("boom"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = db::events::list(&state.db).await.unwrap();
        if let Some(event) = events
            .iter()
            .find(|event| event.kind == "task.failed" && event.payload["name"] == "test.fail_event")
        {
            assert_eq!(event.payload["error"], "boom");
            assert_eq!(event.actor, "system");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for task.failed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    scheduler.shutdown().await;
}

#[tokio::test]
async fn the_cross_seed_scan_interval_setting_controls_the_task_interval() {
    let (state, _dir) = temp_state().await;
    db::settings::set_i64(&state.db, "tasks.cross_seed_scan_interval_hours", 12)
        .await
        .unwrap();
    let scheduler = Scheduler::new(state.clone()).await.unwrap();
    assert!(scheduler.names().contains(&"cross_seed.scan"));
    let row = db::tasks::find(&state.db, "cross_seed.scan")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 12 * 3600);
}
