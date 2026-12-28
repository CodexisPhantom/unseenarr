//! Integration tests for audit/history retention settings and pruning
//! (issue #372).

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use chrono::Utc;
use db::entities::{
    ai_rule_runs, ai_rules, ai_threads, ai_token_usage, audit_log, events, history,
    role_permissions, roles, user_roles,
};
use db::settings::Overrides;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

async fn insert_rule(app: &App, name: &str) -> ai_rules::Model {
    let user_id = owner_id(app).await;
    db::ai_rules::create(
        &app.state.db,
        &user_id,
        db::ai_rules::Values {
            name: name.into(),
            enabled: true,
            event_kind: "movie.added".into(),
            schedule: None,
            next_run_at: None,
            filters: json!({}),
            prompt_template: "Added {{title}}".into(),
            provider_id: None,
            tools: vec![],
            auto_approve: vec![],
            debounce_seconds: 0,
            cooldown_seconds: 0,
            max_runs_per_hour: 10,
            max_tokens_per_day: 1000,
        },
    )
    .await
    .unwrap()
}

async fn insert_event_row(
    app: &App,
    kind: &str,
    dedupe_key: Option<&str>,
    created_at: &str,
) -> events::Model {
    events::ActiveModel {
        kind: Set(kind.into()),
        payload: Set(json!({ "movieId": 1 })),
        actor: Set("system".into()),
        dedupe_key: Set(dedupe_key.map(str::to_owned)),
        created_at: Set(created_at.into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
}

async fn insert_run(
    app: &App,
    rule_id: i32,
    event_id: Option<i32>,
    dedupe_key: &str,
    status: &str,
    created_at: &str,
) -> ai_rule_runs::Model {
    let finished_at = matches!(status, "ok" | "failed" | "skipped").then(|| created_at.to_owned());
    insert_run_at(
        app,
        rule_id,
        event_id,
        dedupe_key,
        status,
        created_at,
        finished_at.as_deref(),
    )
    .await
}

async fn insert_run_at(
    app: &App,
    rule_id: i32,
    event_id: Option<i32>,
    dedupe_key: &str,
    status: &str,
    created_at: &str,
    finished_at: Option<&str>,
) -> ai_rule_runs::Model {
    ai_rule_runs::ActiveModel {
        rule_id: Set(rule_id),
        event_id: Set(event_id),
        dedupe_key: Set(dedupe_key.into()),
        status: Set(status.into()),
        due_at: Set(created_at.into()),
        finished_at: Set(finished_at.map(str::to_owned)),
        created_at: Set(created_at.into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
}

async fn add_ai_provider(app: &App) -> MockServer {
    let server = MockServer::start().await;
    let chunks = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": "Rule reply." } }] })
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(chunks),
        )
        .expect(1)
        .mount(&server)
        .await;
    db::ai_providers::create(
        &app.state.db,
        db::ai_providers::Values {
            name: "Retention provider".into(),
            kind: "openai_compatible".into(),
            url: format!("{}/v1", server.uri()),
            api_key: None,
            model: "gpt-test".into(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    server
}

async fn run_ids(app: &App) -> Vec<i32> {
    ai_rule_runs::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect()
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
    assert_eq!(body["eventsRetentionDays"], 0);
    assert_eq!(body["ruleRunRetentionDays"], 0);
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
        json!({ "eventsRetentionDays": -1 }),
        json!({ "eventsRetentionDays": 3651 }),
        json!({ "ruleRunRetentionDays": -1 }),
        json!({ "ruleRunRetentionDays": 3651 }),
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
async fn event_and_rule_run_retention_can_be_overridden_from_the_environment() {
    let app = App::with_overrides(Overrides::from_vars([
        (
            "UNSEENARR_SETTING_EVENTS_RETENTION_DAYS".to_owned(),
            "9".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_AI_RULE_RUN_RETENTION_DAYS".to_owned(),
            "8".to_owned(),
        ),
    ]))
    .await;
    let (status, body) = app
        .owner(Method::GET, "/api/v1/settings/retention", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["eventsRetentionDays"], 9);
    assert_eq!(body["ruleRunRetentionDays"], 8);
    assert_eq!(
        body["overridden"],
        json!(["eventsRetentionDays", "ruleRunRetentionDays"])
    );
    for (field, variable) in [
        (
            "eventsRetentionDays",
            "UNSEENARR_SETTING_EVENTS_RETENTION_DAYS",
        ),
        (
            "ruleRunRetentionDays",
            "UNSEENARR_SETTING_AI_RULE_RUN_RETENTION_DAYS",
        ),
    ] {
        let (status, body) = app
            .owner(
                Method::PUT,
                "/api/v1/settings/retention",
                Some(json!({ field: 30 })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "setting_overridden");
        assert!(
            body["detail"].as_str().unwrap().contains(variable),
            "{body}"
        );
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

#[tokio::test]
async fn event_and_rule_run_retention_prunes_only_old_finished_rows() {
    let app = App::new().await;
    let rule = insert_rule(&app, "Retention rule").await;

    let old_event = insert_event_row(&app, "movie.added", Some("old:1"), OLD).await;
    let active_event = insert_event_row(&app, "movie.added", Some("old:2"), OLD).await;
    let fresh_event = insert_event_row(&app, "movie.added", Some("fresh:1"), &db::now()).await;

    let old_pending = insert_run(
        &app,
        rule.id,
        Some(active_event.id),
        "key:live:1",
        "pending",
        OLD,
    )
    .await;
    let old_running = insert_run(
        &app,
        rule.id,
        Some(active_event.id),
        "key:live:2",
        "running",
        OLD,
    )
    .await;
    let old_ok = insert_run(&app, rule.id, None, "key:ok", "ok", OLD).await;
    let old_failed = insert_run(&app, rule.id, None, "key:failed", "failed", OLD).await;
    let old_skipped = insert_run(&app, rule.id, None, "key:skipped", "skipped", OLD).await;
    let fresh_ok = insert_run(&app, rule.id, None, "key:fresh", "ok", &db::now()).await;
    let old_created_fresh_finished = insert_run_at(
        &app,
        rule.id,
        None,
        "key:fresh-finish",
        "ok",
        OLD,
        Some(&db::now()),
    )
    .await;
    let fresh_created_old_finished = insert_run_at(
        &app,
        rule.id,
        None,
        "key:old-finish",
        "ok",
        &db::now(),
        Some(OLD),
    )
    .await;

    // Zero, the default, keeps every row.
    assert_eq!(api::retention::prune_events(&app.state).await.unwrap(), 0);
    assert_eq!(
        api::retention::prune_rule_runs(&app.state).await.unwrap(),
        0
    );
    assert_eq!(run_ids(&app).await.len(), 8);

    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "eventsRetentionDays": 30, "ruleRunRetentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["eventsRetentionDays"], 30);
    assert_eq!(body["ruleRunRetentionDays"], 30);
    let audit = db::audit::list(
        &app.state.db,
        &db::audit::Filter {
            action: Some("setting.updated".into()),
            target_kind: Some("setting".into()),
            target_id: Some("retention".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap()
    .0;
    assert_eq!(audit.len(), 1, "{audit:?}");
    let diff = audit[0].data.as_ref().unwrap();
    assert_eq!(diff["eventsRetentionDays"], json!({ "old": 0, "new": 30 }));
    assert_eq!(diff["ruleRunRetentionDays"], json!({ "old": 0, "new": 30 }));
    assert!(diff.get("auditLogRetentionDays").is_none(), "{diff}");

    // The unreferenced old event is gone. The event a pending or running run
    // still points to stays, as does the fresh event.
    let event_ids: Vec<i32> = events::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(event_ids.len(), 2, "{event_ids:?}");
    assert!(event_ids.contains(&active_event.id), "{event_ids:?}");
    assert!(event_ids.contains(&fresh_event.id), "{event_ids:?}");
    assert!(
        db::events::find(&app.state.db, old_event.id)
            .await
            .unwrap()
            .is_none()
    );

    // Only old finished runs are gone, judged by their finish time. Pending
    // and running runs stay, even when their created_at is old, and keep
    // their trigger event.
    for kept in [old_pending.id, old_running.id] {
        let run = db::ai_rules::find_run(&app.state.db, kept)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.event_id, Some(active_event.id));
    }
    let remaining = run_ids(&app).await;
    for kept in [
        old_pending.id,
        old_running.id,
        fresh_ok.id,
        old_created_fresh_finished.id,
    ] {
        assert!(remaining.contains(&kept), "{remaining:?} missing {kept}");
    }
    for removed in [
        old_ok.id,
        old_failed.id,
        old_skipped.id,
        fresh_created_old_finished.id,
    ] {
        assert!(!remaining.contains(&removed), "{remaining:?} has {removed}");
    }

    // The pending run still loads its trigger event in the worker.
    let _provider = add_ai_provider(&app).await;
    let summary = api::ai_rules::process_pending_at(&app.state, Utc::now())
        .await
        .unwrap();
    assert_eq!(summary.succeeded, 1, "{summary:?}");
    let processed = db::ai_rules::find_run(&app.state.db, old_pending.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(processed.status, "ok");
    assert_eq!(processed.event_id, Some(active_event.id));

    // Setting the windows back to zero keeps old rows inserted afterwards.
    let (status, body) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/retention",
            Some(json!({ "eventsRetentionDays": 0, "ruleRunRetentionDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let kept_event = insert_event_row(&app, "movie.added", Some("kept:1"), OLD).await;
    let kept_run = insert_run(&app, rule.id, None, "key:kept", "ok", OLD).await;
    assert_eq!(api::retention::prune_events(&app.state).await.unwrap(), 0);
    assert_eq!(
        api::retention::prune_rule_runs(&app.state).await.unwrap(),
        0
    );
    assert!(
        db::events::find(&app.state.db, kept_event.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db::ai_rules::find_run(&app.state.db, kept_run.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn pruning_an_event_keeps_the_rule_run_dedupe() {
    let app = App::new().await;
    let rule = insert_rule(&app, "Dedupe rule").await;

    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": 1, "title": "Dune" }),
        "system",
        Some("same:1"),
    )
    .await;
    let events_before = db::events::list(&app.state.db).await.unwrap();
    assert_eq!(events_before.len(), 1);
    let runs_before = db::ai_rules::list_runs_for_rule(&app.state.db, rule.id, 10)
        .await
        .unwrap();
    assert_eq!(runs_before.len(), 1);
    assert_eq!(runs_before[0].dedupe_key, "key:same:1");

    // Finish the run first: a pending or running run keeps its event.
    let mut finished: ai_rule_runs::ActiveModel = runs_before[0].clone().into();
    finished.status = Set("ok".into());
    finished.finished_at = Set(Some(db::now()));
    finished.update(&app.state.db).await.unwrap();

    let mut active: events::ActiveModel = events_before[0].clone().into();
    active.created_at = Set(OLD.into());
    active.update(&app.state.db).await.unwrap();
    db::settings::set_i64(&app.state.db, "events.retention_days", 30)
        .await
        .unwrap();
    assert_eq!(api::retention::prune_events(&app.state).await.unwrap(), 1);
    assert!(db::events::list(&app.state.db).await.unwrap().is_empty());

    let runs_after = db::ai_rules::list_runs_for_rule(&app.state.db, rule.id, 10)
        .await
        .unwrap();
    assert_eq!(runs_after.len(), 1);
    assert_eq!(runs_after[0].event_id, None);
    assert_eq!(runs_after[0].dedupe_key, "key:same:1");

    // Re-emitting the same event stores a new event row, but the run that
    // already holds its dedupe key prevents a second run.
    api::events::emit(
        &app.state,
        "movie.added",
        json!({ "movieId": 1, "title": "Dune" }),
        "system",
        Some("same:1"),
    )
    .await;
    assert_eq!(db::events::list(&app.state.db).await.unwrap().len(), 1);
    let runs_after = db::ai_rules::list_runs_for_rule(&app.state.db, rule.id, 10)
        .await
        .unwrap();
    assert_eq!(runs_after.len(), 1);
}
