//! Integration tests for audit/history retention settings and pruning
//! (issue #372).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{
    ai_threads, ai_token_usage, audit_log, history, role_permissions, roles, user_roles,
};
use db::settings::Overrides;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const OLD: &str = "2020-01-01T00:00:00.000Z";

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
        let (status, _, reply) = self.send(method, path, Some(&self.owner), body).await;
        (status, reply)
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

async fn insert_old_audit_row(app: &App) {
    audit_log::ActiveModel {
        created_at: Set(OLD.into()),
        actor_name: Set("old actor".into()),
        action: Set("old.action".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn insert_old_history_row(app: &App) {
    history::ActiveModel {
        event: Set("grabbed".into()),
        data: Set("{}".into()),
        created_at: Set(OLD.into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn audit_total(app: &App) -> u64 {
    db::audit::list(&app.state.db, &db::audit::Filter::default(), 1, 50)
        .await
        .unwrap()
        .1
}

async fn history_total(app: &App) -> u64 {
    db::history::list_page(&app.state.db, &db::history::Filter::default(), None, 1, 50)
        .await
        .unwrap()
        .1
}

#[tokio::test]
async fn defaults_keep_every_row_and_saving_a_window_prunes_at_once() {
    let app = App::new().await;
    insert_old_audit_row(&app).await;
    insert_old_history_row(&app).await;
    let audit_before = audit_total(&app).await;
    let history_before = history_total(&app).await;

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["auditLogRetentionDays"], 0);
    assert_eq!(body["historyRetentionDays"], 0);
    assert_eq!(body["overridden"], json!([]));

    // The default window is zero: the prune functions delete nothing.
    assert_eq!(api::retention::prune_audit(&app.state).await.unwrap(), 0);
    assert_eq!(api::retention::prune_history(&app.state).await.unwrap(), 0);
    assert_eq!(audit_total(&app).await, audit_before);
    assert_eq!(history_total(&app).await, history_before);

    // Out of range values are refused and change nothing.
    for patch in [
        json!({ "auditLogRetentionDays": -1 }),
        json!({ "auditLogRetentionDays": 3651 }),
        json!({ "historyRetentionDays": -1 }),
        json!({ "historyRetentionDays": 3651 }),
    ] {
        let (status, body) = app
            .owner(Method::PUT, "/api/v1/settings/retention", Some(patch))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "validation");
    }

    // Saving the audit window prunes old audit rows at once. The history
    // window is still zero, so its old row stays.
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "auditLogRetentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["auditLogRetentionDays"], 30);
    assert_eq!(body["historyRetentionDays"], 0);
    // The old row is gone. The total is unchanged by the prune alone because
    // saving the setting writes its own fresh audit row.
    let old_rows = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("old.action".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap()
    .1;
    assert_eq!(old_rows, 0);
    assert_eq!(history_total(&app).await, history_before);

    // The daily prune functions use the stored windows.
    db::settings::set_i64(&app.state.db, "history.retention_days", 30)
        .await
        .unwrap();
    assert_eq!(api::retention::prune_history(&app.state).await.unwrap(), 1);
    assert_eq!(history_total(&app).await, history_before - 1);

    // Back to zero: an old row inserted now is kept again.
    insert_old_history_row(&app).await;
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "historyRetentionDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(history_total(&app).await, history_before);
}

#[tokio::test]
async fn retention_settings_permissions_and_environment_override() {
    let app = App::with_overrides(Overrides::from_vars([(
        "UNSEENARR_SETTING_AUDIT_LOG_RETENTION_DAYS".to_owned(),
        "9".to_owned(),
    )]))
    .await;

    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["auditLogRetentionDays"], 9);
    assert_eq!(body["historyRetentionDays"], 0);
    assert_eq!(body["overridden"], json!(["auditLogRetentionDays"]));

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "auditLogRetentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_AUDIT_LOG_RETENTION_DAYS")
    );

    // The other field is not overridden and can still change.
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "historyRetentionDays": 5 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["historyRetentionDays"], 5);

    let reader = app
        .member("retention-reader@example.com", &["settings:read"])
        .await;
    let (status, _, _) = app
        .send(
            Method::GET,
            "/api/v1/settings/retention",
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = app
        .send(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(&reader),
            Some(json!({ "historyRetentionDays": 2 })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["requiredPermission"], "settings:manage");

    let no_access = app
        .member("retention-no-access@example.com", &["system:audit"])
        .await;
    let (status, _, body) = app
        .send(
            Method::GET,
            "/api/v1/settings/retention",
            Some(&no_access),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["requiredPermission"], "settings:read");

    let (status, _, _) = app
        .send(Method::GET, "/api/v1/settings/retention", None, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

async fn owner_id(app: &App) -> String {
    db::auth_schema::user::Entity::find()
        .one(&app.state.db)
        .await
        .unwrap()
        .expect("owner row")
        .id
}

#[tokio::test]
async fn chat_retention_defaults_to_90_days_and_really_deletes_old_chats() {
    let app = App::new().await;
    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["chatRetentionDays"], 90);

    let user_id = owner_id(&app).await;
    let old = db::ai_chat::create_thread(&app.state.db, &user_id, "Old chat", None)
        .await
        .unwrap();
    let fresh = db::ai_chat::create_thread(&app.state.db, &user_id, "Fresh chat", None)
        .await
        .unwrap();
    db::ai_chat::append_part(
        &app.state.db,
        old.id,
        db::ai_chat::ROLE_USER,
        db::ai_chat::KIND_MESSAGE,
        "ancient",
    )
    .await
    .unwrap();
    db::ai_approvals::create_pending(&app.state.db, old.id, "delete_movie", json!({ "id": 1 }))
        .await
        .unwrap();
    db::ai_usage::record(&app.state.db, None, Some(old.id), 42)
        .await
        .unwrap();
    let mut active: ai_threads::ActiveModel = old.clone().into();
    active.updated_at = Set(OLD.into());
    active.update(&app.state.db).await.unwrap();

    assert_eq!(api::retention::prune_chats(&app.state).await.unwrap(), 1);
    assert!(
        db::ai_chat::find_thread(&app.state.db, old.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db::ai_chat::find_thread(&app.state.db, fresh.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db::ai_chat::parts(&app.state.db, old.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        db::ai_approvals::list_for_thread(&app.state.db, old.id)
            .await
            .unwrap()
            .is_empty()
    );
    let usage = ai_token_usage::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].thread_id, None);
    assert_eq!(usage[0].tokens, 42);

    // Changing the setting prunes with the new window at once.
    let second = db::ai_chat::create_thread(&app.state.db, &user_id, "Second old", None)
        .await
        .unwrap();
    let mut active: ai_threads::ActiveModel = second.clone().into();
    active.updated_at = Set(OLD.into());
    active.update(&app.state.db).await.unwrap();
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "chatRetentionDays": 1 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["chatRetentionDays"], 1);
    assert!(
        db::ai_chat::find_thread(&app.state.db, second.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db::ai_chat::find_thread(&app.state.db, fresh.id)
            .await
            .unwrap()
            .is_some()
    );

    // Zero keeps chats forever, and out of range values are refused.
    let kept = db::ai_chat::create_thread(&app.state.db, &user_id, "Kept", None)
        .await
        .unwrap();
    let mut active: ai_threads::ActiveModel = kept.clone().into();
    active.updated_at = Set(OLD.into());
    active.update(&app.state.db).await.unwrap();
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "chatRetentionDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api::retention::prune_chats(&app.state).await.unwrap(), 0);
    assert!(
        db::ai_chat::find_thread(&app.state.db, kept.id)
            .await
            .unwrap()
            .is_some()
    );
    for patch in [
        json!({ "chatRetentionDays": -1 }),
        json!({ "chatRetentionDays": 3651 }),
    ] {
        let (status, body) = app
            .owner(Method::PUT, "/api/v1/settings/retention", Some(patch))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[tokio::test]
async fn chat_retention_can_be_overridden_from_the_environment() {
    let app = App::with_overrides(Overrides::from_vars([(
        "UNSEENARR_SETTING_AI_CHAT_RETENTION_DAYS".to_owned(),
        "9".to_owned(),
    )]))
    .await;
    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["chatRetentionDays"], 9);
    assert_eq!(body["overridden"], json!(["chatRetentionDays"]));
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "chatRetentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "setting_overridden");
}

#[tokio::test]
async fn pruning_a_chat_closes_its_stream_and_prunes_old_token_usage() {
    let app = App::new().await;
    let user_id = owner_id(&app).await;
    let old = db::ai_chat::create_thread(&app.state.db, &user_id, "Old chat", None)
        .await
        .unwrap();
    let mut active: ai_threads::ActiveModel = old.clone().into();
    active.updated_at = Set(OLD.into());
    active.update(&app.state.db).await.unwrap();
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/ai/threads/{}/stream?after=0", old.id))
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &app.owner)
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    ai_token_usage::ActiveModel {
        day: Set("2020-01-01".into()),
        rule_id: Set(None),
        thread_id: Set(None),
        tokens: Set(10),
        created_at: Set(OLD.into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::ai_usage::record(&app.state.db, None, Some(old.id), 42)
        .await
        .unwrap();

    assert_eq!(api::retention::prune_chats(&app.state).await.unwrap(), 1);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the pruned thread's stream closes")
    .unwrap();
    let usage = ai_token_usage::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0].day, db::ai_usage::day_of(&db::now()));
    assert_eq!(usage[0].tokens, 42);
    assert_eq!(usage[0].thread_id, None);

    // Old token usage is pruned even when chat retention is off.
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "chatRetentionDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    ai_token_usage::ActiveModel {
        day: Set("2020-01-01".into()),
        rule_id: Set(None),
        thread_id: Set(None),
        tokens: Set(11),
        created_at: Set(OLD.into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    assert_eq!(api::retention::prune_chats(&app.state).await.unwrap(), 0);
    let days: Vec<String> = ai_token_usage::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.day)
        .collect();
    assert!(
        days.iter()
            .all(|day| day == db::ai_usage::day_of(&db::now())),
        "{days:?}"
    );
}
