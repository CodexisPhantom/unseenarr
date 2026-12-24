use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};

use db::entities::{role_permissions, roles, user_roles};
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
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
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

    /// A user who holds a new role with `permissions`. Returns the user's
    /// cookie and the role id.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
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
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        (user_id, cookie.unwrap(), role.id)
    }
}

const PATH: &str = "/api/v1/settings/recycle-bin";

fn bin_path() -> String {
    std::env::temp_dir()
        .join("unseenarr-recycle-bin-test")
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn the_defaults_are_off_and_seven_days() {
    let app = App::new().await;
    let (status, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply,
        json!({
            "path": "",
            "retentionDays": 7,
            "cleanupIntervalHours": 24,
            "overridden": []
        })
    );
}

#[tokio::test]
async fn a_change_is_stored_and_a_partial_change_keeps_the_rest() {
    let app = App::new().await;
    let bin = bin_path();
    let (status, reply) = app
        .owner(
            Method::PUT,
            PATH,
            Some(json!({ "path": format!("  {bin}  "), "retentionDays": 14 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["path"], bin);
    assert_eq!(reply["retentionDays"], 14);
    assert_eq!(reply["cleanupIntervalHours"], 24);

    let (status, reply) = app
        .owner(
            Method::PUT,
            PATH,
            Some(json!({ "cleanupIntervalHours": 6 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["path"], bin);
    assert_eq!(reply["retentionDays"], 14);
    assert_eq!(reply["cleanupIntervalHours"], 6);

    let (_, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(reply["path"], bin);
    assert_eq!(reply["retentionDays"], 14);
    assert_eq!(reply["cleanupIntervalHours"], 6);
}

#[tokio::test]
async fn an_overridden_field_is_refused_naming_the_environment_variable() {
    let mut app = App::new().await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_RECYCLE_BIN_RETENTION_DAYS".to_owned(),
        "14".to_owned(),
    )]);
    app.router = router(app.state.clone());

    let (status, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["retentionDays"], 14);
    assert_eq!(reply["overridden"], json!(["retentionDays"]));

    let (status, reply) = app
        .owner(Method::PUT, PATH, Some(json!({ "retentionDays": 30 })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_RECYCLE_BIN_RETENTION_DAYS"),
        "{reply}"
    );
}

#[tokio::test]
async fn another_field_saves_while_retention_days_is_overridden() {
    let mut app = App::new().await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_RECYCLE_BIN_RETENTION_DAYS".to_owned(),
        "14".to_owned(),
    )]);
    app.router = router(app.state.clone());

    let (status, reply) = app
        .owner(
            Method::PUT,
            PATH,
            Some(json!({ "cleanupIntervalHours": 6 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["retentionDays"], 14);
    assert_eq!(reply["cleanupIntervalHours"], 6);
}

#[tokio::test]
async fn invalid_values_are_a_422_and_store_nothing() {
    let app = App::new().await;
    for body in [
        json!({ "path": "relative/recycle" }),
        json!({ "retentionDays": 0 }),
        json!({ "retentionDays": 4000 }),
        json!({ "cleanupIntervalHours": 0 }),
        json!({ "cleanupIntervalHours": 9000 }),
    ] {
        let (status, reply) = app.owner(Method::PUT, PATH, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["code"], "validation", "{reply}");
    }
    let (_, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(reply["path"], "");
    assert_eq!(reply["retentionDays"], 7);
    assert_eq!(reply["cleanupIntervalHours"], 24);
}

#[tokio::test]
async fn read_needs_settings_read_and_save_needs_settings_manage() {
    let app = App::new().await;
    let (_, reader, _) = app.member("reader@example.com", &["settings:read"]).await;
    let (_, nobody, _) = app.member("nobody@example.com", &["library:read"]).await;

    let (status, _, _) = app.send(Method::GET, PATH, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, reply) = app
        .send(
            Method::PUT,
            PATH,
            Some(&reader),
            Some(json!({ "retentionDays": 3 })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["requiredPermission"], "settings:manage");

    let (status, _, _) = app.send(Method::GET, PATH, Some(&nobody), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
