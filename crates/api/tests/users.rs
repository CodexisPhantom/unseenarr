use api::access::Caller;
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use db::entities::{role_permissions, roles, user_roles};
use db::users;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;
use unseenarr_core::permission::EffectivePermissions;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

fn request_as(caller: &Caller, method: Method, path: &str, body: Option<Value>) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .extension(caller.clone());
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    request.body(body).unwrap()
}

async fn response_json(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Signals when a request reaches `DatabaseConnection::begin_with_options`,
/// so a test can release its held write lock at a known point in the handler.
#[derive(Clone)]
struct BeginSignal {
    tx: tokio::sync::mpsc::UnboundedSender<()>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for BeginSignal {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().name() == "begin_with_options" {
            let _ = self.tx.send(());
        }
    }
}

fn begin_watcher() -> (
    impl tracing::Subscriber + Send + Sync + 'static,
    tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let subscriber = tracing_subscriber::registry().with(BeginSignal { tx });
    (subscriber, rx)
}

async fn wait_for_begin(rx: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("the request reached its write transaction")
        .expect("the signal channel stays open");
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

impl App {
    async fn owner_role(&self) -> i64 {
        db::roles::list(&self.state.db).await.unwrap()[0]
            .role
            .id
            .into()
    }

    async fn sign_in(&self, email: &str, password: &str) -> (StatusCode, Option<String>, Value) {
        let body = json!({ "email": email, "password": password });
        self.send(Method::POST, "/api/auth/sign-in/email", None, Some(body))
            .await
    }

    async fn me(&self, cookie: &str) -> StatusCode {
        self.send(Method::GET, "/api/v1/me", Some(cookie), None)
            .await
            .0
    }

    async fn owner_id(&self) -> String {
        let (_, users) = self.owner(Method::GET, "/api/v1/users", None).await;
        users[0]["id"].as_str().unwrap().to_owned()
    }

    /// Sends a raw body, for bodies the JSON helper cannot express.
    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        content_type: Option<&str>,
        body: &str,
    ) -> (StatusCode, String, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|value| value.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            content_type,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn a_created_user_signs_in_with_the_given_password() {
    let app = App::new().await;
    let role = db::roles::create(
        &app.state.db,
        "Member",
        None,
        &["library:read".to_owned()].into(),
    )
    .await
    .unwrap()
    .role
    .id;
    let body = json!({
        "name": "Ann", "email": "Ann@Example.com", "password": "a long password", "roleIds": [role]
    });
    let (status, user) = app
        .owner(Method::POST, "/api/v1/users", Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{user}");
    assert_eq!(user["email"], "ann@example.com");
    assert_eq!(user["roles"][0]["name"], "Member");
    assert_eq!(user["disabled"], false);

    let (status, cookie, _) = app.sign_in("ann@example.com", "a long password").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(app.me(&cookie.unwrap()).await, StatusCode::OK);
    // The creation itself left no session behind.
    let sessions = db::auth_schema::session::Entity::find()
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(sessions.len(), 2, "the Owner and the sign-in above");

    let (status, reply) = app.owner(Method::POST, "/api/v1/users", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "email_taken");
}

#[tokio::test]
async fn validates_the_input() {
    let app = App::new().await;
    for (body, field) in [
        (
            json!({ "name": " ", "email": "a@b.co", "password": "a long password" }),
            "name",
        ),
        (
            json!({ "name": "A", "email": "nope", "password": "a long password" }),
            "email",
        ),
        (
            json!({ "name": "A", "email": "a@b.co", "password": "short" }),
            "password",
        ),
        (
            json!({ "name": "A", "email": "a@b.co", "password": "a long password", "roleIds": [999] }),
            "roleIds",
        ),
    ] {
        let (status, reply) = app.owner(Method::POST, "/api/v1/users", Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
}

#[tokio::test]
async fn disabling_ends_the_session_and_blocks_sign_in_until_enabled() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &["library:read"]).await;
    assert_eq!(app.me(&cookie).await, StatusCode::OK);

    let path = format!("/api/v1/users/{id}");
    let (status, user) = app
        .owner(Method::PATCH, &path, Some(json!({ "disabled": true })))
        .await;
    assert_eq!(status, StatusCode::OK, "{user}");
    assert_eq!(user["disabled"], true);
    assert_eq!(app.me(&cookie).await, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app.sign_in("m@example.com", PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = app
        .owner(Method::PATCH, &path, Some(json!({ "disabled": false })))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = app.sign_in("m@example.com", PASSWORD).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_session_for_a_user_disabled_in_the_database_is_refused() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &["library:read"]).await;
    assert_eq!(app.me(&cookie).await, StatusCode::OK);

    // Set the flag alone, as a direct database write would. The session row
    // stays, so only a check of the flag can refuse the next request (#319).
    users::set_disabled(&app.state.db, &id, true).await.unwrap();
    let sessions = db::auth_schema::session::Entity::find()
        .filter(db::auth_schema::session::Column::UserId.eq(&id))
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1, "the session row survived the flag");

    let (status, _, reply) = app
        .send(Method::GET, "/api/v1/me", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{reply}");
    assert_eq!(reply["code"], "unauthorized");

    // The same surviving session works again once the flag clears. Session
    // deletion cannot explain either answer.
    users::set_disabled(&app.state.db, &id, false)
        .await
        .unwrap();
    assert_eq!(app.me(&cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn a_session_is_refused_while_the_policy_marks_the_user_disabled() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &["library:read"]).await;
    assert_eq!(app.me(&cookie).await, StatusCode::OK);

    app.state.policy.disable(&id);
    let (status, _, reply) = app
        .send(Method::GET, "/api/v1/me", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{reply}");
    assert_eq!(reply["code"], "unauthorized");

    app.state.policy.enable(&id);
    assert_eq!(app.me(&cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn a_restart_keeps_users_disabled() {
    let app = App::new().await;
    let (id, _, _) = app.member("m@example.com", &[]).await;
    let path = format!("/api/v1/users/{id}");
    app.owner(Method::PATCH, &path, Some(json!({ "disabled": true })))
        .await;

    let state = AppState::new(app.state.db.clone(), "test secret", None)
        .await
        .unwrap();
    let restarted = App {
        router: router(state.clone()),
        state,
        owner: app.owner.clone(),
        _dir: tempfile::tempdir().unwrap(),
    };
    let (status, _, _) = restarted.sign_in("m@example.com", PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_last_owner_cannot_be_disabled_deleted_or_demoted() {
    let app = App::new().await;
    let owner = app.owner_id().await;
    let path = format!("/api/v1/users/{owner}");
    for patch in [json!({ "disabled": true }), json!({ "roleIds": [] })] {
        let (status, reply) = app.owner(Method::PATCH, &path, Some(patch)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "last_owner");
    }
    let (status, reply) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "last_owner");

    // With a second Owner the first can go.
    let (second, _, _) = app.member("two@example.com", &[]).await;
    let role = app.owner_role().await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{second}"),
            Some(json!({ "roleIds": [role] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["isOwner"], true);
    let (status, _) = app
        .owner(Method::PATCH, &path, Some(json!({ "disabled": true })))
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn concurrent_deletes_cannot_remove_the_last_owner() {
    let app = App::new().await;
    let first = users::enabled_owners(&app.state.db)
        .await
        .unwrap()
        .remove(0);
    let (second, _, _) = app.member("second@example.com", &[]).await;
    let owner_role = app.owner_role().await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{second}"),
            Some(json!({ "roleIds": [owner_role] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(users::enabled_owners(&app.state.db).await.unwrap().len(), 2);

    let caller = Caller::new(
        first.clone(),
        EffectivePermissions::new(true, Vec::<&str>::new()),
        None,
        None,
    );
    let (first_reply, second_reply) = tokio::join!(
        app.router.clone().oneshot(request_as(
            &caller,
            Method::DELETE,
            &format!("/api/v1/users/{first}"),
            None,
        )),
        app.router.clone().oneshot(request_as(
            &caller,
            Method::DELETE,
            &format!("/api/v1/users/{second}"),
            None,
        )),
    );
    let (first_status, first_body) = response_json(first_reply.unwrap()).await;
    let (second_status, second_body) = response_json(second_reply.unwrap()).await;
    let mut statuses = [first_status, second_status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::NO_CONTENT, StatusCode::CONFLICT],
        "{first_body} {second_body}"
    );
    let loser = if first_status == StatusCode::CONFLICT {
        first_body
    } else {
        second_body
    };
    assert_eq!(loser["code"], "last_owner");
    assert_eq!(users::enabled_owners(&app.state.db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_non_owner_cannot_delete_a_user_promoted_to_owner_at_the_same_time() {
    let app = App::new().await;
    let owner = app.owner_id().await;
    let (admin, _, _) = app.member("admin@example.com", &["users:manage"]).await;
    let (target, _, _) = app.member("target@example.com", &[]).await;
    let owner_role = app.owner_role().await;
    let admin_caller = Caller::new(
        admin,
        EffectivePermissions::new(false, ["users:manage"]),
        None,
        None,
    );
    let path = format!("/api/v1/users/{target}");

    // Hold the promotion uncommitted. The delete request starts while the
    // target still looks like a plain member, then waits for the write lock.
    let guard = db::begin_immediate(&app.state.db).await.unwrap();
    users::update_in(
        &guard,
        &target,
        &users::UserUpdate {
            role_assignments: Some(vec![users::RoleAssignment {
                role_id: owner_role as i32,
                library_ids: None,
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (subscriber, mut begins) = begin_watcher();
    let router = app.router.clone();
    let request = request_as(&admin_caller, Method::DELETE, &path, None);
    let delete_task = tokio::spawn(async move {
        router
            .oneshot(request)
            .with_subscriber(subscriber)
            .await
            .unwrap()
    });
    wait_for_begin(&mut begins).await;
    guard.commit().await.unwrap();

    let (delete_status, delete_body) = response_json(delete_task.await.unwrap()).await;
    assert_eq!(delete_status, StatusCode::FORBIDDEN, "{delete_body}");
    assert_eq!(delete_body["code"], "owner_only", "{delete_body}");
    let target = users::find(&app.state.db, &target).await.unwrap().unwrap();
    assert!(target.roles.iter().any(|role| role.is_owner));
    let mut owners = users::enabled_owners(&app.state.db).await.unwrap();
    owners.sort();
    let mut expected = vec![owner, target.user.id];
    expected.sort();
    assert_eq!(owners, expected);
}

#[tokio::test]
async fn concurrent_deletes_of_the_same_user_delete_it_once() {
    let app = App::new().await;
    let owner = app.owner_id().await;
    let (target, _, _) = app.member("target@example.com", &[]).await;
    let caller = Caller::new(
        owner,
        EffectivePermissions::new(true, Vec::<&str>::new()),
        None,
        None,
    );
    let path = format!("/api/v1/users/{target}");

    // Hold the write lock so both requests finish their read checks before
    // either delete transaction can start.
    let guard = db::begin_immediate(&app.state.db).await.unwrap();
    let (first_subscriber, mut first_begins) = begin_watcher();
    let (second_subscriber, mut second_begins) = begin_watcher();
    let first_router = app.router.clone();
    let second_router = app.router.clone();
    let first_request = request_as(&caller, Method::DELETE, &path, None);
    let second_request = request_as(&caller, Method::DELETE, &path, None);
    let first_task = tokio::spawn(async move {
        first_router
            .oneshot(first_request)
            .with_subscriber(first_subscriber)
            .await
            .unwrap()
    });
    let second_task = tokio::spawn(async move {
        second_router
            .oneshot(second_request)
            .with_subscriber(second_subscriber)
            .await
            .unwrap()
    });
    wait_for_begin(&mut first_begins).await;
    wait_for_begin(&mut second_begins).await;
    guard.commit().await.unwrap();

    let (first_reply, second_reply) = tokio::join!(first_task, second_task);
    let (first_status, first_body) = response_json(first_reply.unwrap()).await;
    let (second_status, second_body) = response_json(second_reply.unwrap()).await;
    let mut statuses = [first_status, second_status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND],
        "{first_body} {second_body}"
    );
    let loser = if first_status == StatusCode::NOT_FOUND {
        first_body
    } else {
        second_body
    };
    assert_eq!(loser["code"], "not_found");
    assert!(users::find(&app.state.db, &target).await.unwrap().is_none());

    let filter = db::audit::Filter {
        action: Some("user.deleted".into()),
        target_id: Some(target),
        ..Default::default()
    };
    let (_, total) = db::audit::list(&app.state.db, &filter, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 1, "the delete was audited {total} times");
}

#[tokio::test]
async fn only_an_owner_changes_an_owner() {
    let app = App::new().await;
    let owner = app.owner_id().await;
    let (_, cookie, _) = app
        .member("admin@example.com", &["users:manage", "roles:manage"])
        .await;
    let path = format!("/api/v1/users/{owner}");
    let calls = [
        (Method::PATCH, path.clone(), Some(json!({ "name": "Boss" }))),
        (
            Method::PATCH,
            path.clone(),
            Some(json!({ "password": "another long one" })),
        ),
        (Method::DELETE, path.clone(), None),
        (
            Method::PUT,
            format!("{path}/permissions"),
            Some(json!({ "permissions": [] })),
        ),
    ];
    for (method, path, body) in calls {
        let (status, _, reply) = app.send(method, &path, Some(&cookie), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} {reply}");
        assert_eq!(reply["code"], "owner_only");
    }

    // Not even an admin who holds every permission may hand out the Owner role.
    let (target, _, _) = app.member("t@example.com", &[]).await;
    let role = app.owner_role().await;
    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &format!("/api/v1/users/{target}"),
            Some(&cookie),
            Some(json!({ "roleIds": [role] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "owner_only");
}

#[tokio::test]
async fn roles_and_grants_beyond_the_editors_own_are_refused() {
    let app = App::new().await;
    let (_, cookie, _) = app
        .member("admin@example.com", &["users:manage", "library:read"])
        .await;
    let (target, _, _) = app.member("t@example.com", &[]).await;
    let path = format!("/api/v1/users/{target}");

    let backups = db::roles::create(
        &app.state.db,
        "Backups",
        None,
        &["system:backup".to_owned()].into(),
    )
    .await
    .unwrap()
    .role
    .id;
    let readers = db::roles::create(
        &app.state.db,
        "Readers",
        None,
        &["library:read".to_owned()].into(),
    )
    .await
    .unwrap()
    .role
    .id;
    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &path,
            Some(&cookie),
            Some(json!({ "roleIds": [backups] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "system:backup");
    let (status, _, _) = app
        .send(
            Method::PATCH,
            &path,
            Some(&cookie),
            Some(json!({ "roleIds": [readers] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let grants = format!("{path}/permissions");
    let (status, _, reply) = app
        .send(
            Method::PUT,
            &grants,
            Some(&cookie),
            Some(json!({ "permissions": ["queue:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "queue:manage");
    let (status, _, user) = app
        .send(
            Method::PUT,
            &grants,
            Some(&cookie),
            Some(json!({ "permissions": ["library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{user}");
    assert_eq!(user["permissions"], json!(["library:read"]));

    // The Owner may grant anything, and the grant shows in /me.
    let (status, _) = app
        .owner(
            Method::PUT,
            &grants,
            Some(json!({ "permissions": ["queue:manage", "library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // A grant the editor lacks cannot be taken away either.
    let (status, _, _) = app
        .send(
            Method::PUT,
            &grants,
            Some(&cookie),
            Some(json!({ "permissions": ["library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .owner(
            Method::PUT,
            &grants,
            Some(json!({ "permissions": ["nope:nope"] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_new_password_replaces_the_old_one_and_ends_sessions() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &[]).await;
    let path = format!("/api/v1/users/{id}");
    let (status, _) = app
        .owner(Method::PATCH, &path, Some(json!({ "password": "short" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "password": "another long one" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(app.me(&cookie).await, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app.sign_in("m@example.com", PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app.sign_in("m@example.com", "another long one").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn self_service_password_change_requires_the_current_password_and_ends_sessions() {
    let app = App::new().await;
    let (_, cookie, _) = app.member("m@example.com", &[]).await;
    let (_, second_cookie, _) = app.sign_in("m@example.com", PASSWORD).await;
    let second_cookie = second_cookie.unwrap();
    let path = "/api/v1/me/password";

    let (status, _, reply) = app
        .send(
            Method::PUT,
            path,
            Some(&cookie),
            Some(json!({
                "currentPassword": "not the password",
                "newPassword": "another long one"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "wrong_password");
    assert_eq!(reply["errors"][0]["field"], "currentPassword");
    assert_eq!(
        reply["errors"][0]["message"],
        "The current password is wrong"
    );
    assert_eq!(app.me(&cookie).await, StatusCode::OK);

    let (status, _, reply) = app
        .send(
            Method::PUT,
            path,
            Some(&cookie),
            Some(json!({
                "currentPassword": PASSWORD,
                "newPassword": "short"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "newPassword");
    assert_eq!(app.me(&cookie).await, StatusCode::OK);

    let (status, _, reply) = app
        .send(
            Method::PUT,
            path,
            Some(&cookie),
            Some(json!({
                "currentPassword": PASSWORD,
                "newPassword": "another long one"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    // Both the current session and the other session ended.
    assert_eq!(app.me(&cookie).await, StatusCode::UNAUTHORIZED);
    assert_eq!(app.me(&second_cookie).await, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app.sign_in("m@example.com", PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = app.sign_in("m@example.com", "another long one").await;
    assert_eq!(status, StatusCode::OK);

    let (status, log) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=user.password_changed",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{log}");
    assert_eq!(log["items"][0]["action"], "user.password_changed");
    assert_eq!(log["items"][0]["data"]["password"], "changed");
}

#[tokio::test]
async fn repeated_password_change_attempts_are_rate_limited() {
    let app = App::new().await;
    let (_, cookie, _) = app.member("m@example.com", &[]).await;
    let path = "/api/v1/me/password";
    let body = json!({
        "currentPassword": "not the password",
        "newPassword": "another long one"
    });
    // The same rule as sign-in: 3 attempts per 10 seconds per user and IP.
    for attempt in 1..=3 {
        let (status, _, reply) = app
            .send(Method::PUT, path, Some(&cookie), Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "attempt {attempt}: {reply}");
        assert_eq!(reply["code"], "wrong_password");
    }
    let (status, _, reply) = app.send(Method::PUT, path, Some(&cookie), Some(body)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{reply}");
    assert_eq!(reply["code"], "rate_limited");
    assert_eq!(app.me(&cookie).await, StatusCode::OK);
}

#[tokio::test]
async fn self_lockout_guard_refuses_removing_your_own_last_role_path_to_roles_manage() {
    let app = App::new().await;
    let (id, cookie, _) = app
        .member("admin@example.com", &["users:manage", "roles:manage"])
        .await;
    let path = format!("/api/v1/users/{id}");
    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &path,
            Some(&cookie),
            Some(json!({ "roleIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "last_roles_manage");
    let (_, _, me) = app
        .send(Method::GET, "/api/v1/me", Some(&cookie), None)
        .await;
    assert_eq!(me["permissions"], json!(["users:manage", "roles:manage"]));

    // Another user can lose the role without the guard.
    let (other, _, _) = app.member("other@example.com", &["roles:manage"]).await;
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{other}"),
            Some(json!({ "roleIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn self_lockout_guard_refuses_removing_your_own_last_direct_roles_manage_grant() {
    let app = App::new().await;
    let (id, cookie, role) = app.member("admin@example.com", &["users:manage"]).await;
    let grants = format!("/api/v1/users/{id}/permissions");
    let (status, reply) = app
        .owner(
            Method::PUT,
            &grants,
            Some(json!({ "permissions": ["roles:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, _, reply) = app
        .send(
            Method::PUT,
            &grants,
            Some(&cookie),
            Some(json!({ "permissions": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "last_roles_manage");

    // A role that grants roles:manage keeps the same removal allowed.
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/roles/{role}"),
            Some(json!({ "permissions": ["users:manage", "roles:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, reply) = app
        .send(
            Method::PUT,
            &grants,
            Some(&cookie),
            Some(json!({ "permissions": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

#[tokio::test]
async fn self_lockout_guard_checks_library_scopes_of_roles_manage() {
    let app = App::new().await;
    let lib = db::libraries::create(&app.state.db, "Kids".into())
        .await
        .unwrap()
        .library
        .id;
    let (id, cookie, role) = app
        .member("admin@example.com", &["users:manage", "roles:manage"])
        .await;
    let path = format!("/api/v1/users/{id}");
    for library_ids in [json!([]), json!([lib])] {
        let (status, _, reply) = app
            .send(
                Method::PATCH,
                &path,
                Some(&cookie),
                Some(json!({
                    "roleAssignments": [{ "roleId": role, "libraryIds": library_ids }]
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "last_roles_manage");
    }

    let (grantee, grantee_cookie, _) = app.member("grantee@example.com", &["users:manage"]).await;
    let grants = format!("/api/v1/users/{grantee}/permissions");
    let (status, reply) = app
        .owner(
            Method::PUT,
            &grants,
            Some(json!({ "permissions": ["roles:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for library_ids in [json!([]), json!([lib])] {
        let (status, _, reply) = app
            .send(
                Method::PUT,
                &grants,
                Some(&grantee_cookie),
                Some(json!({
                    "scopedPermissions": [
                        { "permission": "roles:manage", "libraryIds": library_ids }
                    ]
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "last_roles_manage");
    }
}

#[tokio::test]
async fn self_lockout_guard_keeps_a_scoped_roles_manage_path_non_empty() {
    let app = App::new().await;
    let lib = db::libraries::create(&app.state.db, "Kids".into())
        .await
        .unwrap()
        .library
        .id;
    let (id, cookie, role) = app
        .member("scoped@example.com", &["users:manage", "roles:manage"])
        .await;
    let path = format!("/api/v1/users/{id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "roleAssignments": [{ "roleId": role, "libraryIds": [lib] }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &path,
            Some(&cookie),
            Some(json!({
                "roleAssignments": [{ "roleId": role, "libraryIds": [] }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "last_roles_manage");

    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &path,
            Some(&cookie),
            Some(json!({
                "roleAssignments": [{ "roleId": role, "libraryIds": [lib] }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

#[tokio::test]
async fn concurrent_self_lockout_requests_cannot_remove_every_path() {
    let app = App::new().await;
    let (id, cookie, admin_role) = app.member("admin@example.com", &["users:manage"]).await;
    let role_manager = db::roles::create(
        &app.state.db,
        "Role manager",
        None,
        &["roles:manage".to_owned()].into(),
    )
    .await
    .unwrap()
    .role
    .id;
    db::users::set_role_assignments(
        &app.state.db,
        &id,
        &[
            db::users::RoleAssignment {
                role_id: admin_role,
                library_ids: None,
            },
            db::users::RoleAssignment {
                role_id: role_manager,
                library_ids: None,
            },
        ],
    )
    .await
    .unwrap();
    let grants = format!("/api/v1/users/{id}/permissions");
    let (status, reply) = app
        .owner(
            Method::PUT,
            &grants,
            Some(json!({ "permissions": ["roles:manage"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let path = format!("/api/v1/users/{id}");
    let remove_role = json!({
        "roleAssignments": [{ "roleId": admin_role, "libraryIds": null }]
    });
    let remove_grant = json!({ "permissions": [] });
    let ((first, _, first_reply), (second, _, second_reply)) = tokio::join!(
        app.send(Method::PATCH, &path, Some(&cookie), Some(remove_role)),
        app.send(Method::PUT, &grants, Some(&cookie), Some(remove_grant)),
    );
    let mut statuses = [first, second];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "{first_reply} {second_reply}"
    );
    let loser = if first == StatusCode::CONFLICT {
        first_reply
    } else {
        second_reply
    };
    assert_eq!(loser["code"], "last_roles_manage");
    let (_, _, me) = app
        .send(Method::GET, "/api/v1/me", Some(&cookie), None)
        .await;
    assert_eq!(me["permissions"], json!(["users:manage", "roles:manage"]));
}

#[tokio::test]
async fn deleting_a_user_removes_them_and_their_sessions() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &["library:read"]).await;
    let path = format!("/api/v1/users/{id}");
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(app.me(&cookie).await, StatusCode::UNAUTHORIZED);
    assert!(users::find(&app.state.db, &id).await.unwrap().is_none());
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn needs_users_manage() {
    let app = App::new().await;
    let (id, cookie, _) = app.member("m@example.com", &["roles:manage"]).await;
    for (method, path) in [
        (Method::GET, "/api/v1/users".to_owned()),
        (Method::PATCH, format!("/api/v1/users/{id}")),
        (Method::DELETE, format!("/api/v1/users/{id}")),
        (Method::PUT, format!("/api/v1/users/{id}/permissions")),
    ] {
        let (status, _, body) = app.send(method, &path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["requiredPermission"], "users:manage");
    }
}

#[tokio::test]
async fn ownership_moves_to_the_target_in_one_step() {
    let app = App::new().await;
    let old = users::enabled_owners(&app.state.db)
        .await
        .unwrap()
        .remove(0);
    let (target, target_cookie, _) = app.member("new@example.com", &[]).await;
    let (_, _, keep) = app.member("keep@example.com", &[]).await;
    let body = json!({ "targetUserId": target, "password": PASSWORD, "keepRoleId": keep });
    let (status, reply) = app
        .owner(Method::POST, "/api/v1/owner/transfer", Some(body))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    let (status, _, _) = app
        .send(Method::GET, "/api/v1/users", Some(&target_cookie), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let owners = users::enabled_owners(&app.state.db).await.unwrap();
    assert_eq!(owners, std::slice::from_ref(&target));
    let old = users::find(&app.state.db, &old).await.unwrap().unwrap();
    assert_eq!(old.roles.iter().map(|r| r.id).collect::<Vec<_>>(), [keep]);
    // The old Owner's session now has the kept role only.
    let (status, _) = app.owner(Method::GET, "/api/v1/users", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, log) = app
        .send(
            Method::GET,
            "/api/v1/audit-log?action=owner.transferred",
            Some(&target_cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(log["items"][0]["action"], "owner.transferred", "{log}");
}

#[tokio::test]
async fn a_transfer_is_refused_without_the_owner_role_or_the_password() {
    let app = App::new().await;
    let (target, _, _) = app.member("new@example.com", &[]).await;
    let (_, cookie, _) = app.member("other@example.com", &["users:manage"]).await;
    let body = json!({ "targetUserId": target, "password": PASSWORD });

    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/v1/owner/transfer",
            Some(&cookie),
            Some(body.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "owner_only");

    let wrong = json!({ "targetUserId": target, "password": "not the password" });
    let (status, reply) = app
        .owner(Method::POST, "/api/v1/owner/transfer", Some(wrong))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "wrong_password");

    let owner = users::enabled_owners(&app.state.db)
        .await
        .unwrap()
        .remove(0);
    let me = json!({ "targetUserId": owner, "password": PASSWORD });
    let (status, _) = app
        .owner(Method::POST, "/api/v1/owner/transfer", Some(me))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Nothing changed.
    assert_eq!(users::enabled_owners(&app.state.db).await.unwrap(), [owner]);
}

#[tokio::test]
async fn a_transfer_from_a_demoted_owner_is_refused() {
    let app = App::new().await;
    let owner = app.owner_id().await;
    let (target, _, _) = app.member("new@example.com", &[]).await;
    let caller = Caller::new(
        owner.clone(),
        EffectivePermissions::new(true, Vec::<&str>::new()),
        None,
        None,
    );
    db::users::set_roles(&app.state.db, &owner, &std::collections::BTreeSet::new())
        .await
        .unwrap();
    let body = json!({ "targetUserId": target, "password": PASSWORD });
    let response = app
        .router
        .clone()
        .oneshot(request_as(
            &caller,
            Method::POST,
            "/api/v1/owner/transfer",
            Some(body),
        ))
        .await
        .unwrap();
    let (status, reply) = response_json(response).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "owner_only");
    assert!(
        users::enabled_owners(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_disabled_target_is_refused() {
    let app = App::new().await;
    let (target, _, _) = app.member("new@example.com", &[]).await;
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{target}"),
            Some(json!({ "disabled": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({ "targetUserId": target, "password": PASSWORD });
    let (status, reply) = app
        .owner(Method::POST, "/api/v1/owner/transfer", Some(body))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "target_disabled");
    assert_eq!(users::enabled_owners(&app.state.db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn malformed_json_bodies_return_problem_details() {
    let app = App::new().await;

    let (status, content_type, reply) = app
        .send_raw(
            Method::POST,
            "/api/v1/users",
            Some(&app.owner),
            Some("application/json"),
            "{",
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(reply["code"], "bad_request");
    assert_eq!(reply["status"], 400);

    let (status, content_type, reply) = app
        .send_raw(
            Method::POST,
            "/api/v1/users",
            Some(&app.owner),
            Some("application/json"),
            "{}",
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(reply["code"], "validation");
    assert_eq!(reply["status"], 422);

    let (status, content_type, reply) = app
        .send_raw(
            Method::POST,
            "/api/v1/users",
            Some(&app.owner),
            None,
            "{\"name\":\"A\"}",
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{reply}");
    assert_eq!(content_type, "application/problem+json");
    assert_eq!(reply["code"], "unsupported_media_type");
}

#[tokio::test]
async fn bad_query_and_path_params_return_problem_details() {
    let app = App::new().await;
    for path in ["/api/v1/history?page=abc", "/api/v1/movies/abc"] {
        let (status, content_type, reply) = app
            .send_raw(Method::GET, path, Some(&app.owner), None, "")
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {reply}");
        assert_eq!(content_type, "application/problem+json", "{path}");
        assert_eq!(reply["code"], "bad_request", "{path}: {reply}");
    }
}

#[tokio::test]
async fn patch_rejects_the_malformed_email_and_name_create_rejects() {
    let app = App::new().await;
    let (id, _, _) = app.member("m@example.com", &["library:read"]).await;
    let path = format!("/api/v1/users/{id}");
    for email in ["a@b.c", "a@@b.co", "a@b..co", "a b@c.co", ".a@b.co"] {
        let (status, reply) = app
            .owner(Method::PATCH, &path, Some(json!({ "email": email })))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{email}: {reply}");
        assert_eq!(reply["code"], "validation", "{email}");
        assert_eq!(reply["errors"][0]["field"], "email", "{email}");
    }
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": " " })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "name");

    let (_, users) = app.owner(Method::GET, "/api/v1/users", None).await;
    let found = users
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == id)
        .unwrap();
    assert_eq!(found["email"], "m@example.com");
    assert_eq!(found["name"], "Member");

    let (status, user) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "email": "New@Example.COM" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{user}");
    assert_eq!(user["email"], "new@example.com");
}

#[tokio::test]
async fn a_password_change_for_a_user_without_a_password_changes_nothing() {
    let app = App::new().await;
    let (id, _, _) = app.member("m@example.com", &["library:read"]).await;
    db::auth_schema::account::Entity::delete_many()
        .filter(db::auth_schema::account::Column::UserId.eq(id.clone()))
        .exec(&app.state.db)
        .await
        .unwrap();

    let path = format!("/api/v1/users/{id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "name": "Renamed",
                "disabled": true,
                "password": "another long one"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation");
    assert_eq!(reply["errors"][0]["field"], "password");

    let (_, users) = app.owner(Method::GET, "/api/v1/users", None).await;
    let found = users
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == id)
        .unwrap();
    assert_eq!(found["name"], "Member");
    assert_eq!(found["disabled"], false);
}
