//! Integration tests for request tracing and the metrics surface (#382).

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::scheduler::{Interval, Scheduler, Task, TaskHandler};
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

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
        let (_, cookie, status) = app
            .send(
                Method::POST,
                "/api/v1/setup",
                None,
                Some(
                    json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD }),
                ),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        app.owner = cookie.expect("setup sets a session cookie");
        app
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
        request_id: Option<&str>,
    ) -> (String, Option<String>, StatusCode) {
        let reply = self.raw(method, path, cookie, body, request_id).await;
        let status = reply.status;
        let cookie = reply
            .headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        (reply.text, cookie, status)
    }

    async fn raw(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
        request_id: Option<&str>,
    ) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if let Some(request_id) = request_id {
            request = request.header("x-request-id", request_id);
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
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        Reply {
            status,
            headers,
            text: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    // The raw helper returns (text, cookie, status) through `send`; this
    // wrapper keeps call sites short.
    async fn get(&self, path: &str, cookie: Option<&str>) -> Reply {
        self.raw(Method::GET, path, cookie, None, None).await
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.state.policy.admit_next_signup(email);
        let (text, cookie, status) = self
            .send(
                Method::POST,
                "/api/auth/sign-up/email",
                None,
                Some(json!({ "name": "Member", "email": email, "password": PASSWORD })),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let reply: Value = serde_json::from_str(&text).unwrap();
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
            user_id: Set(user_id),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        cookie.unwrap()
    }
}

fn handler<F, Fut>(f: F) -> TaskHandler
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<u64>, String>> + Send + 'static,
{
    Arc::new(move || Box::pin(f()))
}

#[tokio::test]
async fn metrics_endpoint_requires_system_metrics_and_serves_prometheus_text() {
    let app = App::new().await;

    // Unauthenticated: 401.
    let reply = app.get("/api/v1/metrics", None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text);

    // Authenticated without the permission: 403 naming it.
    let plain = app.member("plain@example.com", &["library:read"]).await;
    let reply = app.get("/api/v1/metrics", Some(&plain)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text);
    assert!(reply.text.contains("system:metrics"), "{}", reply.text);

    // With the permission, and for the Owner: Prometheus text.
    let scraper = app.member("scraper@example.com", &["system:metrics"]).await;
    for cookie in [&scraper, &app.owner] {
        let reply = app.get("/api/v1/metrics", Some(cookie)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        let content_type = reply.headers[header::CONTENT_TYPE].to_str().unwrap();
        assert!(content_type.starts_with("text/plain"), "{content_type}");
        for expected in [
            "# TYPE unseenarr_http_requests_total counter",
            "# TYPE unseenarr_http_request_duration_seconds histogram",
            "# TYPE unseenarr_task_runs_total counter",
            "# TYPE unseenarr_queue_depth gauge",
            "# TYPE unseenarr_downloads_by_state gauge",
            "unseenarr_build_info{version=",
            "unseenarr_database_up 1",
            "unseenarr_queue_depth 0",
            "unseenarr_downloads_by_state{state=\"queued\"} 0",
        ] {
            assert!(
                reply.text.contains(expected),
                "{expected} in:\n{}",
                reply.text
            );
        }
    }
}

#[tokio::test]
async fn requests_are_counted_and_correlated_by_request_id() {
    let app = App::new().await;

    // A generated id is stamped on the response.
    let reply = app.get("/api/v1/health", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let generated = reply.headers["x-request-id"].to_str().unwrap();
    assert!(!generated.is_empty());

    // A valid inbound id is reused; an unusable one is replaced.
    let reply = app
        .raw(
            Method::GET,
            "/api/v1/health",
            None,
            None,
            Some("trace-me-1"),
        )
        .await;
    assert_eq!(reply.headers["x-request-id"], "trace-me-1");
    let reply = app
        .raw(
            Method::GET,
            "/api/v1/health",
            None,
            None,
            Some("bad id with spaces"),
        )
        .await;
    let replaced = reply.headers["x-request-id"].to_str().unwrap();
    assert_ne!(replaced, "bad id with spaces");
    assert!(!replaced.contains(' '), "{replaced}");

    // The earlier health requests show up in the counters and histogram.
    let reply = app.get("/api/v1/metrics", Some(&app.owner)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert!(
        reply
            .text
            .contains("unseenarr_http_requests_total{method=\"GET\",status=\"200\"}"),
        "{}",
        reply.text
    );
    assert!(
        reply
            .text
            .contains("unseenarr_http_request_duration_seconds_bucket{le=\"+Inf\"}"),
        "{}",
        reply.text
    );
    // The scrape itself is in flight while it renders the snapshot.
    assert!(
        reply.text.contains("unseenarr_http_requests_in_flight 1"),
        "{}",
        reply.text
    );
}

#[tokio::test]
async fn scheduler_run_outcomes_are_recorded() {
    let app = App::new().await;
    let scheduler = Scheduler::with_tasks(
        app.state.clone(),
        vec![
            Task::new(
                "metrics.test_ok",
                Interval::Fixed(3600),
                handler(|| async { Ok(None) }),
            ),
            Task::new(
                "metrics.test_broken",
                Interval::Fixed(3600),
                handler(|| async { Err::<Option<u64>, String>("boom".to_owned()) }),
            ),
        ],
    )
    .await
    .unwrap();
    scheduler.trigger("metrics.test_ok").await.unwrap();
    scheduler.trigger("metrics.test_broken").await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let reply = app.get("/api/v1/metrics", Some(&app.owner)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        if reply
            .text
            .contains("unseenarr_task_runs_total{task=\"metrics.test_ok\",outcome=\"ok\"} 1")
            && reply.text.contains(
                "unseenarr_task_runs_total{task=\"metrics.test_broken\",outcome=\"failed\"} 1",
            )
        {
            assert!(
                reply
                    .text
                    .contains("unseenarr_task_run_duration_seconds_bucket{le=\"+Inf\"} 2")
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; last scrape:\n{}",
            reply.text
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
