use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use db::settings::{Overrides, get_string, set_i64, set_string};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method as match_method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    backups_dir: PathBuf,
    dir: TempDir,
}

struct RawReply {
    status: StatusCode,
    content_type: String,
    content_disposition: String,
    bytes: Vec<u8>,
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value, RawReply) {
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
    let text = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let content_type = text(header::CONTENT_TYPE);
    let content_disposition = text(header::CONTENT_DISPOSITION);
    let session = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|cookie| cookie.contains("session_token="))
        .map(|cookie| cookie.split(';').next().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (
        status,
        session,
        json,
        RawReply {
            status,
            content_type,
            content_disposition,
            bytes,
        },
    )
}

impl App {
    async fn new() -> Self {
        Self::with_overrides(Overrides::default()).await
    }

    async fn with_overrides(overrides: Overrides) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let backups_dir = dir.path().join("backups");
        let mut state = AppState::new(db, "test secret", None)
            .await
            .unwrap()
            .with_logs_dir(dir.path().join("logs"))
            .with_backups_dir(backups_dir.clone());
        state.settings_overrides = overrides;
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            backups_dir,
            dir,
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
        let (status, session, json, _) = send(&self.router, method, path, cookie, body).await;
        (status, session, json)
    }

    async fn raw(&self, method: Method, path: &str, cookie: Option<&str>) -> RawReply {
        send(&self.router, method, path, cookie, None).await.3
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, json) = self.send(method, path, Some(&self.owner), body).await;
        (status, json)
    }

    async fn backup(&self) -> String {
        let (status, body) = self.owner(Method::POST, "/api/v1/backups", None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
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

/// Ids carry millisecond stamps: wait so two backups never collide.
async fn tick() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_taken_during_activity_restores_to_a_working_instance() {
    let app = App::new().await;
    let db = app.state.db.clone();
    set_string(&db, "test.marker", "before").await.unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicI64::new(0));
    let writer = {
        let (db, stop, writes) = (db.clone(), stop.clone(), writes.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                // Count a write only once it committed; a busy attempt is retried.
                // This is the only writer, so load then store is race free.
                let next = writes.load(Ordering::SeqCst);
                if set_i64(&db, "test.activity", next).await.is_ok() {
                    writes.store(next + 1, Ordering::SeqCst);
                } else {
                    tokio::task::yield_now().await;
                }
            }
        })
    };
    while writes.load(Ordering::SeqCst) < 5 {
        tokio::task::yield_now().await;
    }
    let writes_before = writes.load(Ordering::SeqCst);
    let id = app.backup().await;
    let writes_after = writes.load(Ordering::SeqCst);
    stop.store(true, Ordering::SeqCst);
    writer.await.unwrap();
    assert!(
        writes_after > writes_before,
        "the writer was idle during the backup"
    );
    let produced = writes.load(Ordering::SeqCst);

    set_string(&db, "test.marker", "after").await.unwrap();
    let (status, body) = app
        .owner(Method::POST, &format!("/api/v1/backups/{id}/restore"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["id"], id);
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["pendingRestore"], id);

    // Restart: close the pool, swap the file in, open again.
    db.clone().close().await.unwrap();
    api::backups::apply_pending_restore(app.dir.path())
        .await
        .unwrap();
    assert!(!app.backups_dir.join("restore-pending.json").exists());
    assert!(!app.backups_dir.join("restore-pending.applying").exists());
    let db_path = app.dir.path().join("unseenarr.db");
    assert!(db::check_file(&db_path).await.unwrap());

    // The start moved the live database aside as the safety copy.
    let aside: Vec<PathBuf> = std::fs::read_dir(&app.backups_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("unseenarr.db.before-restore-")
        })
        .map(|entry| entry.path())
        .collect();
    let safety = aside
        .iter()
        .find(|path| {
            let name = path.to_string_lossy();
            !["-wal", "-shm", "-journal"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        })
        .expect("a safety copy of the live database");
    assert!(db::check_file(safety).await.unwrap());
    // It holds the state from before the restore.
    let inspect = tempfile::tempdir().unwrap();
    std::fs::copy(safety, inspect.path().join("unseenarr.db")).unwrap();
    let old = db::connect(inspect.path()).await.unwrap();
    assert_eq!(
        get_string(&old, "test.marker").await.unwrap().as_deref(),
        Some("after")
    );
    old.close().await.unwrap();

    let restored = db::connect(app.dir.path()).await.unwrap();
    assert_eq!(
        get_string(&restored, "test.marker")
            .await
            .unwrap()
            .as_deref(),
        Some("before")
    );
    let activity = db::settings::get_i64(&restored, "test.activity")
        .await
        .unwrap()
        .expect("the writer's value is in the snapshot");
    assert!(
        (0..produced).contains(&activity),
        "{activity} of {produced}"
    );
    let state = AppState::new(restored, "test secret", None)
        .await
        .unwrap()
        .with_backups_dir(app.backups_dir.clone());
    let (status, _, _, _) = send(&router(state), Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_bad_marker_is_set_aside_and_the_database_stays() {
    let app = App::new().await;
    set_string(&app.state.db, "test.marker", "kept")
        .await
        .unwrap();
    std::fs::create_dir_all(&app.backups_dir).unwrap();
    std::fs::write(
        app.backups_dir.join("restore-pending.json"),
        r#"{"id":"../unseenarr.db"}"#,
    )
    .unwrap();
    app.state.db.clone().close().await.unwrap();
    api::backups::apply_pending_restore(app.dir.path())
        .await
        .unwrap();
    assert!(!app.backups_dir.join("restore-pending.json").exists());
    let failed = std::fs::read_dir(&app.backups_dir)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .any(|name| name.starts_with("restore-pending.failed-"));
    assert!(failed);
    let db = db::connect(app.dir.path()).await.unwrap();
    assert_eq!(
        get_string(&db, "test.marker").await.unwrap().as_deref(),
        Some("kept")
    );
}

#[tokio::test]
async fn every_backup_route_requires_auth_and_system_backup() {
    let app = App::new().await;
    let id = app.backup().await;
    let restore = format!("/api/v1/backups/{id}/restore");
    let item = format!("/api/v1/backups/{id}");
    let routes = [
        (Method::GET, "/api/v1/backups".to_owned()),
        (Method::POST, "/api/v1/backups".to_owned()),
        (Method::GET, item.clone()),
        (Method::POST, restore.clone()),
        (Method::DELETE, item.clone()),
    ];

    for (method, path) in &routes {
        let (status, _, body) = app.send(method.clone(), path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_eq!(body["code"], "unauthorized");
    }

    let without = app
        .member("no-backup@example.com", &["system:logs", "library:read"])
        .await;
    for (method, path) in &routes {
        let (status, _, body) = app.send(method.clone(), path, Some(&without), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body["requiredPermission"], "system:backup");
    }

    let with = app.member("backup@example.com", &["system:backup"]).await;
    let expected = [
        StatusCode::OK,
        StatusCode::CREATED,
        StatusCode::OK,
        StatusCode::ACCEPTED,
        StatusCode::NO_CONTENT,
    ];
    for ((method, path), expected) in routes.iter().zip(expected) {
        if *method == Method::POST && path == "/api/v1/backups" {
            tick().await;
        }
        let (status, _, body) = app.send(method.clone(), path, Some(&with), None).await;
        assert_eq!(status, expected, "{method} {path}: {body}");
    }
}

#[tokio::test]
async fn downloads_a_backup_and_rejects_bad_ids() {
    let app = App::new().await;
    let id = app.backup().await;
    std::fs::write(app.dir.path().join("secret"), "top-secret-key").unwrap();

    let reply = app
        .raw(
            Method::GET,
            &format!("/api/v1/backups/{id}"),
            Some(&app.owner),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.content_type, "application/octet-stream");
    assert_eq!(
        reply.content_disposition,
        format!("attachment; filename=\"{id}\"")
    );
    assert_eq!(
        reply.bytes,
        std::fs::read(app.backups_dir.join(&id)).unwrap()
    );
    assert!(reply.bytes.starts_with(b"SQLite format 3"));

    let missing = app
        .raw(
            Method::GET,
            "/api/v1/backups/unseenarr-2020-01-01T00-00-00-000Z.db",
            Some(&app.owner),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    for path in [
        "/api/v1/backups/..%2Fsecret",
        "/api/v1/backups/..%5Csecret",
        "/api/v1/backups/secret",
        "/api/v1/backups/..",
        "/api/v1/backups/restore-pending.json",
    ] {
        for method in [Method::GET, Method::DELETE] {
            let reply = app.raw(method, path, Some(&app.owner)).await;
            assert!(
                matches!(
                    reply.status,
                    StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
                ),
                "{path} returned {}",
                reply.status
            );
            assert!(!String::from_utf8_lossy(&reply.bytes).contains("top-secret-key"));
        }
        let reply = app
            .raw(Method::POST, &format!("{path}/restore"), Some(&app.owner))
            .await;
        assert!(
            matches!(
                reply.status,
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
            ),
            "{path}/restore returned {}",
            reply.status
        );
    }
    let (status, body) = app
        .owner(Method::GET, "/api/v1/backups/..%2Fsecret", None)
        .await;
    assert!(
        status == StatusCode::BAD_REQUEST && body["code"] == "invalid_backup"
            || status == StatusCode::NOT_FOUND
    );
    assert!(app.dir.path().join("secret").exists());
}

#[tokio::test]
async fn restore_refuses_a_file_that_is_not_a_database_and_delete_clears_the_marker() {
    let app = App::new().await;
    std::fs::create_dir_all(&app.backups_dir).unwrap();
    let bad = "unseenarr-2020-01-01T00-00-00-000Z.db";
    std::fs::write(app.backups_dir.join(bad), b"not a database").unwrap();
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("/api/v1/backups/{bad}/restore"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation");
    assert_eq!(body["errors"][0]["field"], "id");

    let id = app.backup().await;
    let (status, _) = app
        .owner(Method::POST, &format!("/api/v1/backups/{id}/restore"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/backups/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["pendingRestore"], Value::Null);
    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/backups/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn restore_staging_refuses_a_backup_from_a_newer_schema() {
    use better_auth::seaorm::sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use better_auth::seaorm::sea_orm::{ConnectionTrait, SqlxSqliteConnector, Statement};

    let app = App::new().await;
    let id = app.backup().await;
    // Record a migration this build does not know in the backup file, as a
    // newer build's backup would carry.
    let path = app.backups_dir.join(&id);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path))
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);
    conn.execute_raw(Statement::from_string(
        conn.get_database_backend(),
        "INSERT INTO seaql_migrations (version, applied_at) \
         VALUES ('m9999_from_the_future', 0)",
    ))
    .await
    .unwrap();
    conn.close().await.unwrap();

    let (status, body) = app
        .owner(Method::POST, &format!("/api/v1/backups/{id}/restore"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation");
    assert_eq!(body["errors"][0]["field"], "id");
    assert!(
        body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("newer"),
        "{body}"
    );
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["pendingRestore"], Value::Null);
}

#[tokio::test]
async fn retention_prunes_old_backups_but_never_the_safety_copies() {
    let app = App::new().await;
    set_i64(&app.state.db, "backups.retention", 1)
        .await
        .unwrap();
    std::fs::create_dir_all(&app.backups_dir).unwrap();
    let safety = app
        .backups_dir
        .join("pre-restore-2020-01-01T00-00-00-000Z.db");
    std::fs::write(&safety, b"safety").unwrap();

    let first = app.backup().await;
    tick().await;
    let second = app.backup().await;
    assert_ne!(first, second);

    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], second);
    assert!(items[0]["sizeBytes"].as_u64().unwrap() > 0);
    assert!(items[0]["createdAt"].as_str().unwrap().ends_with('Z'));
    assert!(safety.exists());
}

#[tokio::test]
async fn the_scheduled_run_skips_while_the_newest_backup_is_fresh() {
    let app = App::new().await;
    assert!(
        api::backups::run_scheduled(&app.state)
            .await
            .unwrap()
            .is_none()
    );
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    tick().await;
    api::backups::run_scheduled(&app.state).await.unwrap();
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn backup_settings_have_defaults_validate_and_save() {
    let app = App::new().await;
    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/backup", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["intervalHours"], 24);
    assert_eq!(body["retention"], 7);
    assert_eq!(body["overridden"], json!([]));

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/backup",
            Some(json!({ "intervalHours": 6, "retention": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["intervalHours"], 6);
    assert_eq!(body["retention"], 3);
    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/backup", None)
        .await;
    assert_eq!(body["retention"], 3);

    for patch in [
        json!({ "intervalHours": 0 }),
        json!({ "intervalHours": 8761 }),
        json!({ "retention": 0 }),
        json!({ "retention": 101 }),
    ] {
        let (status, body) = app
            .owner(Method::PUT, "/api/v1/settings/backup", Some(patch))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "validation");
    }

    let reader = app.member("reader@example.com", &["settings:read"]).await;
    let (status, _, _) = app
        .send(Method::GET, "/api/v1/settings/backup", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/backup",
            Some(&reader),
            Some(json!({ "retention": 2 })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["requiredPermission"], "settings:manage");
}

#[tokio::test]
async fn an_environment_override_wins_and_refuses_changes() {
    let app = App::with_overrides(Overrides::from_vars([(
        "UNSEENARR_SETTING_BACKUPS_RETENTION".to_owned(),
        "5".to_owned(),
    )]))
    .await;
    let (_, body) = app
        .owner(Method::GET, "/api/v1/settings/backup", None)
        .await;
    assert_eq!(body["retention"], 5);
    assert_eq!(body["overridden"], json!(["retention"]));

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/backup",
            Some(json!({ "retention": 2 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_BACKUPS_RETENTION")
    );

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/backup",
            Some(json!({ "intervalHours": 12 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn prune_keeps_the_staged_restore_and_removes_stale_partials() {
    let app = App::new().await;
    set_i64(&app.state.db, "backups.retention", 1)
        .await
        .unwrap();
    let older = app.backup().await;
    tick().await;
    let newer = app.backup().await;
    // Retention 1 already pruned the older one: stage the newer, then add
    // two more so the staged one falls out of the window.
    assert_ne!(older, newer);
    let (status, body) = app
        .owner(
            Method::POST,
            &format!("/api/v1/backups/{newer}/restore"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let stale = app
        .backups_dir
        .join("unseenarr-2020-01-01T00-00-00-000Z.db.partial");
    std::fs::write(&stale, b"crash").unwrap();
    tick().await;
    let _third = app.backup().await;
    tick().await;
    let _fourth = app.backup().await;

    assert!(app.backups_dir.join(&newer).exists());
    assert!(!stale.exists());
    let marker = std::fs::read_to_string(app.backups_dir.join("restore-pending.json")).unwrap();
    assert!(marker.contains(&newer));
    let (_, list) = app.owner(Method::GET, "/api/v1/backups", None).await;
    assert_eq!(list["pendingRestore"], newer);
}

#[tokio::test]
async fn a_backup_and_restore_keeps_definition_indexers_working() {
    let app = App::new().await;
    let server = MockServer::start().await;
    Mock::given(match_method("GET"))
        .and(query_param("key", "restored-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<table></table>"))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: tracker
name: Tracker
description: A cardigann test definition
language: en-US
type: public
encoding: UTF-8
links:
  - __LINK__
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings:
  - name: username
    type: text
  - name: password
    type: password
search:
  path: search
  inputs:
    key: "{{ .Config.password }}"
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.cat
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#
    .replace("__LINK__", &server.uri());
    db::definitions::sync(
        &app.state.db,
        Some(db::definitions::SourceInput {
            values: vec![db::definitions::Values {
                definition_id: "tracker".to_owned(),
                name: "Tracker".to_owned(),
                description: "A cardigann test definition".to_owned(),
                schema_version: 11,
                source: db::definitions::CUSTOM.to_owned(),
                content: yaml,
                content_hash: "hash-tracker".to_owned(),
                source_commit: None,
                replaces: Vec::new(),
            }],
            errors: Vec::new(),
        }),
        None,
    )
    .await
    .unwrap();
    let (status, created) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Tracker",
                "kind": "cardigann",
                "url": server.uri(),
                "definitionId": "tracker",
                "settings": {
                    "username": "alice",
                    "password": "restored-key"
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let backup_id = app.backup().await;

    let (status, changed) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{id}"),
            Some(json!({
                "settings": { "username": "bob", "password": "changed-key" }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["settings"], json!({ "username": "bob" }));

    let (status, body) = app
        .owner(
            Method::POST,
            &format!("/api/v1/backups/{backup_id}/restore"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    app.state.db.clone().close().await.unwrap();
    api::backups::apply_pending_restore(app.dir.path())
        .await
        .unwrap();

    let restored = db::connect(app.dir.path()).await.unwrap();
    let stored = db::indexers::find(&restored, id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.definition_id.as_deref(), Some("tracker"));
    assert_eq!(stored.settings["username"], "alice");
    assert_eq!(
        db::secret::decrypt(
            &db::secret::SecretKey::derive("test secret"),
            stored.settings["password"].as_str().unwrap()
        )
        .unwrap()
        .expose(),
        "restored-key"
    );
    assert!(
        db::definitions::find(&restored, "tracker")
            .await
            .unwrap()
            .is_some()
    );

    let state = AppState::new(restored, "test secret", None)
        .await
        .unwrap()
        .with_backups_dir(app.backups_dir.clone());
    let (status, _, indexer, _) = send(
        &router(state.clone()),
        Method::GET,
        &format!("/api/v1/indexers/{id}"),
        Some(&app.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["definitionId"], "tracker");
    assert_eq!(indexer["settings"], json!({ "username": "alice" }));
    assert!(!indexer.to_string().contains("restored-key"));

    let (status, _, test, _) = send(
        &router(state),
        Method::POST,
        &format!("/api/v1/indexers/{id}/test"),
        Some(&app.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{test}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
