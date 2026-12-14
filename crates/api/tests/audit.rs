use api::{AppState, audit, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use totp_rs::{Algorithm, Secret, TOTP};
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
        Self::with_trusted_proxies(None).await
    }

    async fn with_trusted_proxies(trusted_proxies: Option<&str>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None)
            .await
            .unwrap()
            .with_trusted_proxies(audit::parse_trusted_proxies(trusted_proxies).unwrap());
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
        self.send_peer(method, path, cookie, body, None, None).await
    }

    /// A request from `peer`, optionally behind a proxy that sent
    /// `forwarded_for` as its `X-Forwarded-For` header.
    async fn send_peer(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
        peer: Option<std::net::SocketAddr>,
        forwarded_for: Option<&str>,
    ) -> (StatusCode, Option<String>, Value) {
        let (status, cookies, reply) = self
            .exchange_peer(method, path, cookie, body, peer, forwarded_for)
            .await;
        let cookie = cookies
            .iter()
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        (status, cookie, reply)
    }

    /// A request that keeps every `Set-Cookie` header of the reply. The
    /// two-factor challenge rides on one of them, beside the clearing
    /// session cookie `send` would hand back.
    async fn exchange(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Vec<String>, Value) {
        self.exchange_peer(method, path, cookie, body, None, None)
            .await
    }

    async fn exchange_peer(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
        peer: Option<std::net::SocketAddr>,
        forwarded_for: Option<&str>,
    ) -> (StatusCode, Vec<String>, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(peer) = peer {
            request = request.extension(ConnectInfo(peer));
        }
        if let Some(forwarded_for) = forwarded_for {
            request = request.header("x-forwarded-for", forwarded_for);
        }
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
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookies,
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

/// Every live cookie of a reply as one `Cookie` header value, as a
/// browser cookie jar would send them back.
fn cookie_header(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .filter(|cookie| !cookie.contains("Max-Age=0"))
        .map(|cookie| cookie.split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The `name=value` pair of the live session cookie in a reply.
fn live_session_pair(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .find(|cookie| cookie.contains("session_token=") && !cookie.contains("Max-Age=0"))
        .expect("a live session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// The current authenticator code for a `totpURI` from enrolment.
fn totp_code(uri: &str) -> String {
    let secret = uri
        .split("secret=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        Secret::Encoded(secret.to_owned()).to_bytes().unwrap(),
        None,
        String::new(),
    )
    .unwrap()
    .generate_current()
    .unwrap()
}

fn actions(log: &Value) -> Vec<&str> {
    log["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["action"].as_str().unwrap())
        .collect()
}

impl App {
    async fn log(&self, query: &str) -> Value {
        self.log_with(&self.owner, query).await
    }

    async fn log_with(&self, cookie: &str, query: &str) -> Value {
        let (status, _, body) = self
            .send(
                Method::GET,
                &format!("/api/v1/audit-log{query}"),
                Some(cookie),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

#[tokio::test]
async fn setup_and_the_sign_in_events_are_recorded() {
    let app = App::new().await;
    let sign_in = json!({ "email": "owner@example.com", "password": PASSWORD });
    let (status, cookie, _) = app
        .send(Method::POST, "/api/auth/sign-in/email", None, Some(sign_in))
        .await;
    assert_eq!(status, StatusCode::OK);
    let wrong = json!({ "email": "owner@example.com", "password": "not the password" });
    let (status, _, _) = app
        .send(Method::POST, "/api/auth/sign-in/email", None, Some(wrong))
        .await;
    assert!(status.is_client_error());
    let (status, _, _) = app
        .send(
            Method::POST,
            "/api/auth/sign-out",
            cookie.as_deref(),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let log = app.log("").await;
    assert_eq!(
        actions(&log),
        [
            "auth.sign_out",
            "auth.sign_in_failed",
            "auth.sign_in",
            "setup.completed"
        ]
    );
    let items = log["items"].as_array().unwrap();
    assert_eq!(items[0]["actorName"], "Owner");
    assert_eq!(items[1]["actorName"], "owner@example.com");
    assert_eq!(items[1]["actorUserId"], Value::Null);
    assert_eq!(items[3]["targetKind"], "user");
    assert_eq!(items[3]["targetId"], items[2]["targetId"]);
}

#[tokio::test]
async fn changing_a_role_writes_one_row_with_the_old_and_new_permissions() {
    let app = App::new().await;
    let (status, role) = app
        .owner(
            Method::POST,
            "/api/v1/roles",
            Some(json!({ "name": "Reader", "permissions": ["library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{role}");
    let id = role["id"].as_i64().unwrap();
    let patch = json!({ "permissions": ["library:read", "queue:read"] });
    let (status, _) = app
        .owner(Method::PATCH, &format!("/api/v1/roles/{id}"), Some(patch))
        .await;
    assert_eq!(status, StatusCode::OK);

    let log = app.log("?action=role.updated").await;
    assert_eq!(log["total"], 1);
    let row = &log["items"][0];
    assert_eq!(row["targetKind"], "role");
    assert_eq!(row["targetId"], id.to_string());
    assert_eq!(row["actorName"], "Owner");
    assert_eq!(
        row["data"],
        json!({ "permissions": {
            "old": ["library:read"],
            "new": ["library:read", "queue:read"],
        } })
    );

    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/roles/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let log = app.log("?targetKind=role").await;
    assert_eq!(
        actions(&log),
        ["role.deleted", "role.updated", "role.created"]
    );
}

#[tokio::test]
async fn a_secret_never_reaches_the_log() {
    let app = App::new().await;
    let (status, user) = app
        .owner(
            Method::POST,
            "/api/v1/users",
            Some(
                json!({ "name": "Ann", "email": "ann@example.com", "password": "first secret pw" }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{user}");
    let id = user["id"].as_str().unwrap();
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/users/{id}"),
            Some(json!({ "password": "second secret pw", "name": "Anne" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, key) = app
        .owner(
            Method::POST,
            "/api/v1/me/api-keys",
            Some(json!({ "name": "tool", "permissions": ["library:read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{key}");

    let log = app.log("").await;
    let text = log.to_string();
    for secret in [
        "first secret pw",
        "second secret pw",
        key["key"].as_str().unwrap(),
    ] {
        assert!(!text.contains(secret), "the log holds a secret");
    }
    let updated = app.log("?action=user.updated").await;
    assert_eq!(
        updated["items"][0]["data"],
        json!({ "password": "changed", "name": { "old": "Ann", "new": "Anne" } })
    );
    assert_eq!(
        actions(&app.log("?action=api_key.created").await),
        ["api_key.created"]
    );
}

#[tokio::test]
async fn a_row_stays_readable_after_its_actor_is_deleted() {
    let app = App::new().await;
    let (user_id, cookie, _) = app.member("m@example.com", &["roles:manage"]).await;
    let (status, _, _) = app
        .send(
            Method::POST,
            "/api/v1/roles",
            Some(&cookie),
            Some(json!({ "name": "Made by Member", "permissions": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/users/{user_id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let log = app.log("?action=role.created").await;
    assert_eq!(log["total"], 1);
    assert_eq!(log["items"][0]["actorName"], "Member");
    assert_eq!(log["items"][0]["actorUserId"], Value::Null);
}

#[tokio::test]
async fn filters_and_pages_the_log() {
    let app = App::new().await;
    for name in ["A", "B", "C"] {
        app.owner(
            Method::POST,
            "/api/v1/roles",
            Some(json!({ "name": name, "permissions": [] })),
        )
        .await;
    }
    let page = app.log("?action=role.created&pageSize=2&page=2").await;
    assert_eq!(page["total"], 3);
    assert_eq!(page["page"], 2);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);

    let from = app.log("?from=2999-01-01T00:00:00Z").await;
    assert_eq!(from["total"], 0);
    let to = app.log("?to=2999-01-01T00:00:00Z").await;
    assert_eq!(to["total"], 4);
    let owner = app.log("").await["items"][0]["actorUserId"].clone();
    let by_actor = app
        .log(&format!("?actor={}", owner.as_str().unwrap()))
        .await;
    assert_eq!(by_actor["total"], 4);

    for query in ["?from=yesterday", "?pageSize=501", "?page=0"] {
        let (status, _) = app
            .owner(Method::GET, &format!("/api/v1/audit-log{query}"), None)
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
    }
}

#[tokio::test]
async fn needs_system_audit() {
    let app = App::new().await;
    let (_, cookie, _) = app.member("m@example.com", &["library:read"]).await;
    let (status, _, body) = app
        .send(Method::GET, "/api/v1/audit-log", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["requiredPermission"], "system:audit");
    let (_, cookie, _) = app.member("a@example.com", &["system:audit"]).await;
    let (status, _, _) = app
        .send(Method::GET, "/api/v1/audit-log", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn audit_ip_comes_from_x_forwarded_for_behind_a_trusted_proxy() {
    let app = App::with_trusted_proxies(Some("10.0.0.0/8")).await;
    let sign_in = json!({ "email": "owner@example.com", "password": PASSWORD });
    // The peer is the trusted proxy; the client is the entry it forwarded.
    // The spoofed entry left of it is not read.
    let (status, _, _) = app
        .send_peer(
            Method::POST,
            "/api/auth/sign-in/email",
            None,
            Some(sign_in.clone()),
            Some("10.0.0.2:7979".parse().unwrap()),
            Some("198.51.100.1, 203.0.113.7, 10.0.0.1"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // An untrusted peer cannot spoof the header: its own address is recorded.
    let (status, _, _) = app
        .send_peer(
            Method::POST,
            "/api/auth/sign-in/email",
            None,
            Some(sign_in),
            Some("192.0.2.9:7979".parse().unwrap()),
            Some("203.0.113.7"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let log = app.log("?action=auth.sign_in").await;
    let items = log["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // Newest first.
    assert_eq!(items[0]["ipAddress"], "192.0.2.9");
    assert_eq!(items[1]["ipAddress"], "203.0.113.7");
}

#[tokio::test]
async fn two_factor_completion_is_the_recorded_sign_in() {
    let app = App::new().await;
    // Reads the log with a session that never signs out, so the checks
    // below can run between the Owner's own sign-ins and sign-outs.
    let (_, auditor, _) = app.member("auditor@example.com", &["system:audit"]).await;
    async fn sign_ins(app: &App, auditor: &str) -> Value {
        app.log_with(auditor, "?action=auth.sign_in").await
    }

    // Enrol TOTP. Confirming the enrolment while already signed in is
    // not a sign-in, so it writes no row.
    let enable = json!({ "password": PASSWORD, "method": "totp", "issuer": "Unseenarr" });
    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/auth/two-factor/enable",
            Some(&app.owner),
            Some(enable),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let codes: Vec<String> = reply["backupCodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|code| code.as_str().unwrap().to_owned())
        .collect();
    let uri = reply["totpURI"].as_str().unwrap().to_owned();
    let (status, cookies, reply) = app
        .exchange(
            Method::POST,
            "/api/auth/two-factor/verify-totp",
            Some(&app.owner),
            Some(json!({ "code": totp_code(&uri) })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let owner_id = reply["user"]["id"].as_str().unwrap().to_owned();
    let enrolled_session = live_session_pair(&cookies);
    assert_eq!(sign_ins(&app, &auditor).await["total"], 0);

    let (status, _, _) = app
        .send(
            Method::POST,
            "/api/auth/sign-out",
            Some(&enrolled_session),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // The password step stops at the challenge. It establishes no
    // session, so it records neither a sign-in nor a failure.
    let password = json!({ "email": "owner@example.com", "password": PASSWORD });
    let (status, cookies, reply) = app
        .exchange(
            Method::POST,
            "/api/auth/sign-in/email",
            None,
            Some(password.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["twoFactorRedirect"], true);
    let challenge = cookie_header(&cookies);
    assert_eq!(sign_ins(&app, &auditor).await["total"], 0);

    // A wrong code is a failed sign-in. The code itself is never logged.
    let (status, _, _) = app
        .exchange(
            Method::POST,
            "/api/auth/two-factor/verify-totp",
            Some(&challenge),
            Some(json!({ "code": "000000" })),
        )
        .await;
    assert!(status.is_client_error(), "{status}");
    let failed = app.log_with(&auditor, "?action=auth.sign_in_failed").await;
    assert_eq!(failed["total"], 1, "{failed}");
    let row = &failed["items"][0];
    assert_eq!(row["actorName"], "two-factor");
    assert_eq!(row["actorUserId"], Value::Null);
    assert_eq!(row["data"], json!({ "method": "totp" }));

    // The right code finishes the sign-in, and that is the recorded one.
    let (status, cookies, reply) = app
        .exchange(
            Method::POST,
            "/api/auth/two-factor/verify-totp",
            Some(&challenge),
            Some(json!({ "code": totp_code(&uri) })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let session = live_session_pair(&cookies);
    let log = sign_ins(&app, &auditor).await;
    assert_eq!(log["total"], 1, "{log}");
    let row = &log["items"][0];
    assert_eq!(row["actorName"], "Owner");
    assert_eq!(row["targetKind"], "user");
    assert_eq!(row["targetId"], owner_id);
    assert_eq!(row["data"], json!({ "method": "totp" }));

    // A recovery code finishes the next sign-in the same way.
    let (status, _, _) = app
        .send(
            Method::POST,
            "/api/auth/sign-out",
            Some(&session),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, cookies, reply) = app
        .exchange(
            Method::POST,
            "/api/auth/sign-in/email",
            None,
            Some(password),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["twoFactorRedirect"], true);
    let challenge = cookie_header(&cookies);
    let (status, _, reply) = app
        .exchange(
            Method::POST,
            "/api/auth/two-factor/verify-backup-code",
            Some(&challenge),
            Some(json!({ "code": codes[0] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let log = sign_ins(&app, &auditor).await;
    assert_eq!(log["total"], 2, "{log}");
    let items = log["items"].as_array().unwrap();
    // Newest first: the recovery code sign-in, then the TOTP one.
    assert_eq!(items[0]["data"], json!({ "method": "backup_code" }));
    assert_eq!(items[1]["data"], json!({ "method": "totp" }));
}

#[tokio::test]
async fn failed_passkey_sign_in_is_recorded() {
    let app = App::new().await;
    // No browser authenticator is available here, so the assertion is
    // fake and the library refuses it. A real passkey sign-in cannot be
    // driven from this harness. Its success reply shape is covered by
    // the classifier tests in the audit module.
    let fake = json!({
        "id": "fake-credential-id",
        "rawId": "fake-raw-id",
        "response": {
            "authenticatorData": "fake",
            "clientDataJSON": "fake",
            "signature": "fake",
        },
        "type": "public-key",
    });
    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/auth/passkey/verify-authentication",
            None,
            Some(fake),
        )
        .await;
    assert!(status.is_client_error(), "{status} {reply}");

    let log = app.log("?action=auth.sign_in_failed").await;
    assert_eq!(log["total"], 1, "{log}");
    let row = &log["items"][0];
    assert_eq!(row["actorName"], "passkey");
    assert_eq!(row["actorUserId"], Value::Null);
    assert_eq!(row["data"], json!({ "method": "passkey" }));
    assert_eq!(app.log("?action=auth.sign_in").await["total"], 0);
}
