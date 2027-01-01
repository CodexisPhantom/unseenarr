//! Integration tests for the documented automation settings (issue #585).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, Set, Statement};
use db::entities::{role_permissions, roles, user_roles};
use db::settings::Overrides;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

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
        Self::with_overrides(Overrides::default()).await
    }

    async fn with_overrides(overrides: Overrides) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = overrides;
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

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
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

async fn sign_in(router: &Router) -> String {
    let body = json!({ "email": "owner@example.com", "password": PASSWORD });
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/sign-in/email")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|cookie| cookie.contains("session_token="))
        .map(|cookie| cookie.split(';').next().unwrap().to_owned())
        .expect("sign in sets a session cookie")
}

#[tokio::test]
async fn new_settings_endpoints_report_the_documented_defaults() {
    let app = App::new().await;

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/search", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "minimumSeeders": 1,
            "missingRunLimit": 10,
            "missingSearchDelayMs": 1000,
            "rankAutomaticIndexers": true,
            "overridden": []
        })
    );

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/downloads", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "stalledTimeoutMinutes": 360,
            "compatRefreshIntervalSeconds": 5,
            "overridden": []
        })
    );

    let (status, body) = app.owner(Method::GET, "/api/v1/settings/tasks", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "paused": false,
            "rssSyncIntervalMinutes": 30,
            "missingSearchIntervalHours": 24,
            "metadataRefreshIntervalHours": 24,
            "subtitleSearchIntervalHours": 24,
            "diskScanIntervalHours": 24,
            "requestsExpireIntervalHours": 24,
            "trashSyncIntervalHours": 24,
            "overridden": []
        })
    );

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/requests", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "maxOpenPerUser": 20,
            "expiryDays": 7,
            "overridden": []
        })
    );

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/import", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["requestTimeoutSeconds"], 300,
        "import timeout default: {body}"
    );
    assert_eq!(body["useHardlinks"], true);
    assert_eq!(body["skipFreeSpaceCheck"], false);
    assert_eq!(body["extraFileExtensions"], "srt,ass,ssa,sub,idx");
}

#[tokio::test]
async fn partial_updates_change_only_the_fields_that_are_sent() {
    let app = App::new().await;

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "minimumSeeders": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["minimumSeeders"], 3);
    assert_eq!(body["missingRunLimit"], 10);
    let (_, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "missingRunLimit": 5, "missingSearchDelayMs": 250 })),
        )
        .await;
    assert_eq!(body["minimumSeeders"], 3);
    assert_eq!(body["missingRunLimit"], 5);
    assert_eq!(body["missingSearchDelayMs"], 250);

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/downloads",
            Some(json!({ "stalledTimeoutMinutes": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stalledTimeoutMinutes"], 0);
    assert_eq!(body["compatRefreshIntervalSeconds"], 5);
    let (_, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/downloads",
            Some(json!({ "compatRefreshIntervalSeconds": 30 })),
        )
        .await;
    assert_eq!(body["stalledTimeoutMinutes"], 0);
    assert_eq!(body["compatRefreshIntervalSeconds"], 30);

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tasks",
            Some(json!({ "paused": true, "rssSyncIntervalMinutes": 15 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], true);
    assert_eq!(body["rssSyncIntervalMinutes"], 15);
    assert_eq!(body["missingSearchIntervalHours"], 24);
    let (_, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tasks",
            Some(json!({ "diskScanIntervalHours": 6 })),
        )
        .await;
    assert_eq!(body["paused"], true);
    assert_eq!(body["rssSyncIntervalMinutes"], 15);
    assert_eq!(body["diskScanIntervalHours"], 6);

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/requests",
            Some(json!({ "expiryDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["maxOpenPerUser"], 20);
    assert_eq!(body["expiryDays"], 0);
    let (_, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/requests",
            Some(json!({ "maxOpenPerUser": 0 })),
        )
        .await;
    assert_eq!(body["maxOpenPerUser"], 0);
    assert_eq!(body["expiryDays"], 0);

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/import",
            Some(json!({ "requestTimeoutSeconds": 45 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requestTimeoutSeconds"], 45);
    assert_eq!(body["useHardlinks"], true);
    assert_eq!(body["extraFileExtensions"], "srt,ass,ssa,sub,idx");
}

#[tokio::test]
async fn out_of_range_values_are_a_422_and_store_nothing() {
    let app = App::new().await;
    for (path, patch) in [
        ("/api/v1/settings/search", json!({ "minimumSeeders": -1 })),
        ("/api/v1/settings/search", json!({ "missingRunLimit": -1 })),
        (
            "/api/v1/settings/search",
            json!({ "missingSearchDelayMs": 3_600_001 }),
        ),
        (
            "/api/v1/settings/downloads",
            json!({ "stalledTimeoutMinutes": -1 }),
        ),
        (
            "/api/v1/settings/downloads",
            json!({ "compatRefreshIntervalSeconds": 86_401 }),
        ),
        (
            "/api/v1/settings/tasks",
            json!({ "rssSyncIntervalMinutes": 0 }),
        ),
        (
            "/api/v1/settings/tasks",
            json!({ "diskScanIntervalHours": 8761 }),
        ),
        ("/api/v1/settings/requests", json!({ "maxOpenPerUser": -1 })),
        ("/api/v1/settings/requests", json!({ "expiryDays": 3651 })),
        (
            "/api/v1/settings/import",
            json!({ "requestTimeoutSeconds": 0 }),
        ),
        (
            "/api/v1/settings/import",
            json!({ "requestTimeoutSeconds": 86_401 }),
        ),
    ] {
        let (status, body) = app.owner(Method::PUT, path, Some(patch)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {body}");
        assert_eq!(body["code"], "validation", "{path}: {body}");
    }

    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/search", None)
        .await;
    assert_eq!(
        body,
        json!({
            "minimumSeeders": 1,
            "missingRunLimit": 10,
            "missingSearchDelayMs": 1000,
            "rankAutomaticIndexers": true,
            "overridden": []
        })
    );
    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/import", None)
        .await;
    assert_eq!(body["requestTimeoutSeconds"], 300);
}

#[tokio::test]
async fn environment_overrides_win_and_only_block_the_overridden_field() {
    let app = App::with_overrides(Overrides::from_vars([
        (
            "UNSEENARR_SETTING_SEARCH_MINIMUM_SEEDERS".to_owned(),
            "4".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_SEARCH_RANK_AUTOMATIC_INDEXERS".to_owned(),
            "false".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_DOWNLOADS_STALLED_TIMEOUT_MINUTES".to_owned(),
            "90".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_AUTOMATION_PAUSED".to_owned(),
            "true".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_TASKS_RSS_SYNC_INTERVAL_MINUTES".to_owned(),
            "12".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_REQUESTS_MAX_OPEN_PER_USER".to_owned(),
            "9".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_IMPORT_REQUEST_TIMEOUT_SECONDS".to_owned(),
            "40".to_owned(),
        ),
    ]))
    .await;

    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/search", None)
        .await;
    assert_eq!(body["minimumSeeders"], 4);
    assert_eq!(body["rankAutomaticIndexers"], false);
    assert_eq!(
        body["overridden"],
        json!(["minimumSeeders", "rankAutomaticIndexers"])
    );
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "minimumSeeders": 2 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_SEARCH_MINIMUM_SEEDERS")
    );
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "rankAutomaticIndexers": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_SEARCH_RANK_AUTOMATIC_INDEXERS")
    );
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/search",
            Some(json!({ "missingRunLimit": 4 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["minimumSeeders"], 4);
    assert_eq!(body["missingRunLimit"], 4);
    assert_eq!(body["rankAutomaticIndexers"], false);

    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/downloads", None)
        .await;
    assert_eq!(body["stalledTimeoutMinutes"], 90);
    assert_eq!(body["overridden"], json!(["stalledTimeoutMinutes"]));
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/downloads",
            Some(json!({ "stalledTimeoutMinutes": 60 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/downloads",
            Some(json!({ "compatRefreshIntervalSeconds": 10 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["compatRefreshIntervalSeconds"], 10);

    let (_, body) = app.owner(Method::GET, "/api/v1/settings/tasks", None).await;
    assert_eq!(body["paused"], true);
    assert_eq!(body["rssSyncIntervalMinutes"], 12);
    assert_eq!(
        body["overridden"],
        json!(["paused", "rssSyncIntervalMinutes"])
    );
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tasks",
            Some(json!({ "paused": false })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_AUTOMATION_PAUSED")
    );
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tasks",
            Some(json!({ "missingSearchIntervalHours": 6 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], true);
    assert_eq!(body["missingSearchIntervalHours"], 6);

    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/requests", None)
        .await;
    assert_eq!(body["maxOpenPerUser"], 9);
    assert_eq!(body["overridden"], json!(["maxOpenPerUser"]));
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/requests",
            Some(json!({ "maxOpenPerUser": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/requests",
            Some(json!({ "expiryDays": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/import", None)
        .await;
    assert_eq!(body["requestTimeoutSeconds"], 40);
    assert_eq!(body["overridden"], json!(["requestTimeoutSeconds"]));
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/import",
            Some(json!({ "requestTimeoutSeconds": 20 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/import",
            Some(json!({ "skipFreeSpaceCheck": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requestTimeoutSeconds"], 40);
    assert_eq!(body["skipFreeSpaceCheck"], true);
}

#[tokio::test]
async fn settings_routes_need_settings_read_to_read_and_settings_manage_to_change() {
    let app = App::new().await;
    let reader = app.member("reader@example.com", &["settings:read"]).await;
    let nobody = app.member("nobody@example.com", &["library:read"]).await;

    for path in [
        "/api/v1/settings/search",
        "/api/v1/settings/downloads",
        "/api/v1/settings/tasks",
        "/api/v1/settings/requests",
        "/api/v1/settings/import",
        "/api/v1/settings/recycle-bin",
    ] {
        let (status, _, body) = app.send(Method::GET, path, Some(&reader), None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        let (status, _, body) = app.send(Method::GET, path, Some(&nobody), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        let (status, _, body) = app
            .send(Method::PUT, path, Some(&reader), Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(
            body["requiredPermission"], "settings:manage",
            "{path}: {body}"
        );
    }
}

#[tokio::test]
async fn the_pause_survives_a_restart() {
    let (db, dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    let mut app = App {
        router: router(state.clone()),
        state,
        owner: String::new(),
        _dir: dir,
    };
    let setup = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
    let (status, cookie, reply) = app
        .send(Method::POST, "/api/v1/setup", None, Some(setup))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    app.owner = cookie.unwrap();

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tasks",
            Some(json!({ "paused": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], true);

    app.state.db.close().await.unwrap();
    let db = db::connect(app._dir.path()).await.unwrap();
    let state = AppState::new(db, "test secret", None).await.unwrap();
    let reopened_router = router(state.clone());
    let cookie = sign_in(&reopened_router).await;
    let reopened = App {
        router: reopened_router,
        state,
        owner: cookie,
        _dir: app._dir,
    };
    let (status, body) = reopened
        .owner(Method::GET, "/api/v1/settings/tasks", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], true);
}

#[tokio::test]
async fn oversized_environment_overrides_are_clamped_like_the_consumers() {
    let app = App::with_overrides(Overrides::from_vars([
        (
            "UNSEENARR_SETTING_SEARCH_MINIMUM_SEEDERS".to_owned(),
            i64::MAX.to_string(),
        ),
        (
            "UNSEENARR_SETTING_DOWNLOADS_STALLED_TIMEOUT_MINUTES".to_owned(),
            i64::MAX.to_string(),
        ),
        (
            "UNSEENARR_SETTING_REQUESTS_EXPIRY_DAYS".to_owned(),
            i64::MAX.to_string(),
        ),
    ]))
    .await;

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/search", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["minimumSeeders"], i64::from(u32::MAX));

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/downloads", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stalledTimeoutMinutes"], i64::MAX / 60);

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/requests", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["expiryDays"],
        db::requests::MAX_EXPIRY_DAYS_FOR_SECONDS
    );
}

#[tokio::test]
async fn settings_reads_fail_internal_when_the_settings_table_is_unreadable() {
    let app = App::new().await;
    app.state
        .db
        .execute_raw(Statement::from_string(
            app.state.db.get_database_backend(),
            "DROP TABLE settings".to_owned(),
        ))
        .await
        .unwrap();

    for path in [
        "/api/v1/settings/search",
        "/api/v1/settings/downloads",
        "/api/v1/settings/tasks",
        "/api/v1/settings/requests",
        "/api/v1/settings/import",
    ] {
        let (status, body) = app.owner(Method::GET, path, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}: {body}");
        assert_eq!(body["code"], "internal", "{path}: {body}");
    }

    for (path, body) in [
        ("/api/v1/settings/search", json!({ "minimumSeeders": 2 })),
        (
            "/api/v1/settings/downloads",
            json!({ "stalledTimeoutMinutes": 60 }),
        ),
        ("/api/v1/settings/tasks", json!({ "paused": true })),
        ("/api/v1/settings/requests", json!({ "expiryDays": 3 })),
        (
            "/api/v1/settings/import",
            json!({ "requestTimeoutSeconds": 60 }),
        ),
        (
            "/api/v1/settings/recycle-bin",
            json!({ "retentionDays": 3 }),
        ),
    ] {
        let (status, reply) = app.owner(Method::PUT, path, Some(body)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}: {reply}");
        assert_eq!(reply["code"], "internal", "{path}: {reply}");
    }
}
