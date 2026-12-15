use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header, request};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use db::auth_schema::{account, passkey, session, two_factor, user};
use serde_json::{Value, json};
use tempfile::TempDir;
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "correct horse";

struct App {
    router: Router,
    /// What a browser sends as `Origin`: scheme, host and port, never a path.
    origin: String,
    /// The mount prefix a sub-path base URL puts in front of every route.
    prefix: String,
    state: AppState,
    _dir: TempDir,
}

struct Reply {
    status: StatusCode,
    /// Every `Set-Cookie` header of the response.
    cookies: Vec<String>,
    body: Value,
}

impl Reply {
    /// The `Set-Cookie` header of the session token.
    fn session_cookie(&self) -> &str {
        self.cookies
            .iter()
            .find(|cookie| cookie.contains("session_token="))
            .expect("a session cookie")
    }

    /// `name=value` of the session cookie, as a browser sends it back.
    fn session_pair(&self) -> &str {
        self.session_cookie().split(';').next().unwrap()
    }

    /// A live session cookie was set (not a clearing one).
    fn has_session(&self) -> bool {
        self.cookies
            .iter()
            .any(|cookie| cookie.contains("session_token=") && !cookie.contains("Max-Age=0"))
    }

    /// Every live cookie as one `Cookie` header value, as a browser sends
    /// them back. The two-factor challenge rides on its own cookie.
    fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .filter(|cookie| !cookie.contains("Max-Age=0"))
            .map(|cookie| cookie.split(';').next().unwrap())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl App {
    async fn new(base_url: Option<&str>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", base_url).await.unwrap();
        Self {
            router: router(state.clone()),
            origin: base_url
                .and_then(api::base_path::origin)
                .unwrap_or_else(|| "http://unseenarr.test".to_owned()),
            prefix: api::base_path::from_url(base_url),
            state,
            _dir: dir,
        }
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            cookies,
            body,
        }
    }

    /// A request as a browser on the app's own origin sends it.
    fn request(&self, method: &str, path: &str, cookie: Option<&str>) -> request::Builder {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{}", self.prefix, path))
            .header(header::HOST, HOST);
        if let Some(cookie) = cookie {
            request = request
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, &self.origin);
        }
        request
    }

    async fn post(&self, path: &str, body: Value, cookie: Option<&str>) -> Reply {
        let request = self
            .request("POST", path, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(request).await
    }

    async fn put(&self, path: &str, body: Value, cookie: Option<&str>) -> Reply {
        let request = self
            .request("PUT", path, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(request).await
    }

    async fn get(&self, path: &str, cookie: Option<&str>) -> Reply {
        let request = self.request("GET", path, cookie).body(Body::empty());
        self.send(request.unwrap()).await
    }

    async fn sign_up(&self, password: &str) -> Reply {
        let body = json!({ "name": "Owner", "email": EMAIL, "password": password });
        self.post("/api/auth/sign-up/email", body, None).await
    }

    /// Creates the Owner through the first-run setup. Returns the user id.
    async fn seed_user(&self) -> String {
        let body = json!({ "name": "Owner", "email": EMAIL, "password": PASSWORD });
        let reply = self.post("/api/v1/setup", body, None).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["id"].as_str().unwrap().to_owned()
    }

    async fn sign_in(&self, password: &str) -> Reply {
        self.sign_in_as(EMAIL, password).await
    }

    async fn sign_in_as(&self, email: &str, password: &str) -> Reply {
        let body = json!({ "email": email, "password": password });
        self.post("/api/auth/sign-in/email", body, None).await
    }

    /// A second user through one admitted sign-up. Returns the id and the
    /// session cookie pair of that sign-up.
    async fn create_member(&self, email: &str) -> (String, String) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let reply = self.post("/api/auth/sign-up/email", body, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let id = reply.body["user"]["id"].as_str().unwrap().to_owned();
        (id, reply.session_pair().to_owned())
    }

    /// Enrols TOTP for the signed-in cookie and verifies it. Returns the
    /// recovery codes the library generated and the cookie header to use
    /// next: verifying replaces the session, like a browser cookie jar sees.
    async fn enrol_totp(&self, cookie: &str) -> (Vec<String>, String) {
        let body = json!({ "password": PASSWORD, "method": "totp", "issuer": "Unseenarr" });
        let reply = self
            .post("/api/auth/two-factor/enable", body, Some(cookie))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let codes: Vec<String> = reply.body["backupCodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|code| code.as_str().unwrap().to_owned())
            .collect();
        let uri = reply.body["totpURI"].as_str().unwrap();
        let secret = uri
            .split("secret=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        let totp = TOTP::new(
            Algorithm::SHA1,
            6,
            1,
            30,
            Secret::Encoded(secret.to_owned()).to_bytes().unwrap(),
            None,
            String::new(),
        )
        .unwrap();
        let code = totp.generate_current().unwrap();
        let reply = self
            .post(
                "/api/auth/two-factor/verify-totp",
                json!({ "code": code }),
                Some(cookie),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let cookie = if reply.has_session() {
            reply.cookie_header()
        } else {
            cookie.to_owned()
        };
        (codes, cookie)
    }

    async fn me(&self, cookie: &str) -> Reply {
        self.get("/api/v1/me", Some(cookie)).await
    }
}

#[tokio::test]
async fn auth_routes_are_mounted() {
    let app = App::new(None).await;
    app.seed_user().await;
    let reply = app.get("/api/auth/ok", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body["ok"], true);
}

#[tokio::test]
async fn public_sign_up_is_refused() {
    let app = App::new(None).await;
    // Before setup the auth routes answer `setup_required`.
    let reply = app.sign_up(PASSWORD).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.body["code"], "setup_required");
    assert!(reply.cookies.is_empty());
    assert!(
        user::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );

    // After setup, sign-up stays closed.
    app.seed_user().await;
    let body = json!({ "name": "Second", "email": "second@example.com", "password": PASSWORD });
    let reply = app.post("/api/auth/sign-up/email", body, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body["code"], "signup_closed");
    assert_eq!(
        user::Entity::find().all(&app.state.db).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn an_admission_cannot_be_spent_on_another_email() {
    let app = App::new(None).await;
    app.seed_user().await;

    // An admission opened for one address refuses a sign-up for another
    // address, and the refusal does not spend the admission (#321).
    app.state.policy.admit_next_signup("member@example.com");
    let body = json!({ "name": "Mallory", "email": "mallory@example.com", "password": PASSWORD });
    let reply = app.post("/api/auth/sign-up/email", body, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(reply.body["code"], "signup_closed");
    assert_eq!(
        user::Entity::find().all(&app.state.db).await.unwrap().len(),
        1
    );

    // The sign-up the admission was opened for still passes, once. Case
    // does not matter, because the library stores the address lowercased.
    let body = json!({ "name": "Member", "email": "Member@Example.com", "password": PASSWORD });
    let reply = app.post("/api/auth/sign-up/email", body, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        user::Entity::find().all(&app.state.db).await.unwrap().len(),
        2
    );

    // The admission is spent.
    let body = json!({ "name": "Again", "email": "again@example.com", "password": PASSWORD });
    let reply = app.post("/api/auth/sign-up/email", body, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
}

#[tokio::test]
async fn concurrent_signups_only_the_admitted_email_succeeds() {
    let app = App::new(None).await;
    app.seed_user().await;
    app.state.policy.admit_next_signup("member@example.com");

    // Whichever request reaches validation first, the admitted address
    // wins and the other one is refused (#321).
    let attacker =
        json!({ "name": "Mallory", "email": "mallory@example.com", "password": PASSWORD });
    let member = json!({ "name": "Member", "email": "member@example.com", "password": PASSWORD });
    let (attacker, member) = tokio::join!(
        app.post("/api/auth/sign-up/email", attacker, None),
        app.post("/api/auth/sign-up/email", member, None),
    );
    assert_eq!(attacker.status, StatusCode::FORBIDDEN, "{}", attacker.body);
    assert_eq!(member.status, StatusCode::OK, "{}", member.body);
    let users = user::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(users.len(), 2);
    assert!(
        users
            .iter()
            .any(|user| user.email.as_deref() == Some("member@example.com"))
    );
    assert!(
        !users
            .iter()
            .any(|user| user.email.as_deref() == Some("mallory@example.com"))
    );
}

#[tokio::test]
async fn a_public_signup_waits_for_the_signup_lock() {
    let app = App::new(None).await;
    app.seed_user().await;

    // Internal creation holds this lock. A direct sign-up request waits
    // behind it instead of running while an admission is open (#321).
    let guard = app.state.policy.signup_lock().lock().await;
    app.state.policy.admit_next_signup("member@example.com");
    let body = json!({ "name": "Member", "email": "member@example.com", "password": PASSWORD });
    let mut pending = Box::pin(app.post("/api/auth/sign-up/email", body, None));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), &mut pending)
            .await
            .is_err(),
        "the sign-up finished while the lock was held"
    );
    drop(guard);
    let reply = pending.await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

#[tokio::test]
async fn sign_in_session_read_and_sign_out() {
    let app = App::new(None).await;
    app.seed_user().await;

    let signed_in = app.sign_in(PASSWORD).await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    let cookie = signed_in.session_cookie();
    assert!(cookie.starts_with("better-auth.session_token="), "{cookie}");
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(cookie.contains(attribute), "{attribute} missing: {cookie}");
    }
    assert!(!cookie.contains("Secure"), "{cookie}");
    let pair = signed_in.session_pair();

    let read = app.get("/api/auth/get-session", Some(pair)).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["user"]["email"], EMAIL);

    let signed_out = app.post("/api/auth/sign-out", json!({}), Some(pair)).await;
    assert_eq!(signed_out.status, StatusCode::OK, "{}", signed_out.body);
    let cleared = signed_out.session_cookie();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");

    // The session is gone on the server, not only in the browser.
    let read = app.get("/api/auth/get-session", Some(pair)).await;
    assert_eq!(read.body, Value::Null);
}

#[tokio::test]
async fn session_lasts_thirty_days() {
    let app = App::new(None).await;
    app.seed_user().await;
    let sessions = session::Entity::find().all(&app.state.db).await.unwrap();
    let lifetime = sessions[0].expires_at - sessions[0].created_at;
    // SQLite stores whole seconds, so the 30-day lifetime can read as 29
    // days once truncated.
    assert!(matches!(lifetime.num_days(), 29 | 30), "{lifetime:?}");
}

#[tokio::test]
async fn session_days_setting_applies_at_restart_and_refuses_bad_values() {
    let mut app = App::new(None).await;
    app.seed_user().await;
    let signed_in = app.sign_in(PASSWORD).await;
    let pair = signed_in.session_pair().to_owned();

    let reply = app.get("/api/v1/settings/auth", Some(&pair)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["sessionDays"], 30);

    for bad in [0, -1, 3651] {
        let reply = app
            .put(
                "/api/v1/settings/auth",
                json!({ "sessionDays": bad }),
                Some(&pair),
            )
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {}",
            reply.body
        );
        assert_eq!(reply.body["code"], "validation");
    }
    let reply = app.get("/api/v1/settings/auth", Some(&pair)).await;
    assert_eq!(reply.body["sessionDays"], 30);

    let reply = app
        .put(
            "/api/v1/settings/auth",
            json!({ "sessionDays": 7 }),
            Some(&pair),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["sessionDays"], 7);

    // The running auth instance keeps its startup value until a restart.
    let signed_in = app.sign_in(PASSWORD).await;
    assert!(
        signed_in.session_cookie().contains("Max-Age=2592000"),
        "{}",
        signed_in.session_cookie()
    );

    app.state = AppState::new(app.state.db.clone(), "test secret", None)
        .await
        .unwrap();
    app.router = router(app.state.clone());
    let signed_in = app.sign_in(PASSWORD).await;
    let cookie = signed_in.session_cookie();
    assert!(cookie.contains("Max-Age=604800"), "{cookie}");
    let sessions = session::Entity::find().all(&app.state.db).await.unwrap();
    assert!(
        sessions.iter().any(|row| {
            let lifetime = row.expires_at - row.created_at;
            matches!(lifetime.num_days(), 6 | 7)
        }),
        "no session with the configured lifetime"
    );

    // An environment override wins and refuses changes.
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_AUTH_SESSION_DAYS".to_owned(),
        "9".to_owned(),
    )]);
    app.router = router(app.state.clone());
    let reply = app.get("/api/v1/settings/auth", Some(&pair)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["sessionDays"], 9);
    assert_eq!(reply.body["overridden"], json!(["sessionDays"]));
    let reply = app
        .put(
            "/api/v1/settings/auth",
            json!({ "sessionDays": 7 }),
            Some(&pair),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert_eq!(reply.body["code"], "setting_overridden");
    assert!(
        reply.body["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_AUTH_SESSION_DAYS")
    );
}

#[tokio::test]
async fn session_read_without_a_cookie_returns_no_session() {
    let app = App::new(None).await;
    app.seed_user().await;
    let read = app.get("/api/auth/get-session", None).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body, Value::Null);
}

#[tokio::test]
async fn wrong_password_is_refused() {
    let app = App::new(None).await;
    app.seed_user().await;
    let reply = app.sign_in("wrong password").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(reply.cookies.is_empty());
}

#[tokio::test]
async fn repeated_failed_sign_ins_are_rate_limited() {
    let app = App::new(None).await;
    app.seed_user().await;
    let wrong = format!("{PASSWORD}-wrong");
    // The library rule for sign-in paths: 3 requests per 10 seconds.
    for attempt in 1..=3 {
        let reply = app.sign_in(&wrong).await;
        assert_eq!(
            reply.status,
            StatusCode::UNAUTHORIZED,
            "attempt {attempt}: {}",
            reply.body
        );
    }
    let reply = app.sign_in(&wrong).await;
    assert_eq!(
        reply.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        reply.body
    );
    assert!(reply.cookies.is_empty());
}

#[tokio::test]
async fn disabled_user_cannot_sign_in() {
    let app = App::new(None).await;
    let user_id = app.seed_user().await;
    app.state.policy.disable(&user_id);
    let reply = app.sign_in(PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["code"], "FAILED_TO_CREATE_SESSION");
    assert!(reply.cookies.is_empty());
}

#[tokio::test]
async fn a_wrong_password_for_a_disabled_user_looks_like_any_wrong_password() {
    let app = App::new(None).await;
    let user_id = app.seed_user().await;
    let enabled = app.sign_in("wrong password").await;
    assert_eq!(enabled.status, StatusCode::UNAUTHORIZED);
    assert!(enabled.cookies.is_empty());

    // Without the correct password, a disabled account is indistinguishable
    // from an enabled one or a missing one (#34). The disabled answer only
    // appears after the password checks out, in the test above.
    app.state.policy.disable(&user_id);
    let disabled = app.sign_in("wrong password").await;
    assert_eq!(disabled.status, enabled.status);
    assert_eq!(disabled.body["code"], enabled.body["code"]);
    assert!(disabled.cookies.is_empty());
}

#[tokio::test]
async fn password_hash_is_argon2() {
    let app = App::new(None).await;
    app.seed_user().await;
    let accounts = account::Entity::find().all(&app.state.db).await.unwrap();
    let hash = accounts[0].password.as_deref().unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
}

#[tokio::test]
async fn cookie_is_secure_when_the_base_url_is_https() {
    let app = App::new(Some("https://unseenarr.example.com")).await;
    app.seed_user().await;
    let reply = app.sign_in(PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let cookie = reply.session_cookie();
    assert!(cookie.starts_with("__Secure-better-auth.session_token="));
    for attribute in ["Secure", "HttpOnly", "SameSite=Lax"] {
        assert!(cookie.contains(attribute), "{attribute} missing: {cookie}");
    }
}

#[tokio::test]
async fn cookie_is_secure_when_the_base_url_scheme_is_uppercase_https() {
    let app = App::new(Some("HTTPS://unseenarr.example.com")).await;
    app.seed_user().await;
    let reply = app.sign_in(PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let cookie = reply.session_cookie();
    assert!(cookie.starts_with("__Secure-better-auth.session_token="));
    assert!(cookie.contains("Secure"), "{cookie}");
}

#[tokio::test]
async fn unknown_auth_route_is_not_the_app() {
    let app = App::new(None).await;
    app.seed_user().await;
    let reply = app.get("/api/auth/nope", None).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn totp_enrolment_challenges_sign_in_and_a_recovery_code_works_once() {
    let app = App::new(None).await;
    let owner_id = app.seed_user().await;
    let signed_in = app.sign_in(PASSWORD).await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    let pair = signed_in.session_pair().to_owned();

    let (codes, pair) = app.enrol_totp(&pair).await;
    assert_eq!(codes.len(), 10, "{codes:?}");
    let found = user::Entity::find_by_id(&owner_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.two_factor_enabled, Some(true));

    // Password sign-in now stops at the challenge: no session yet.
    app.post("/api/auth/sign-out", json!({}), Some(&pair)).await;
    let challenged = app.sign_in(PASSWORD).await;
    assert_eq!(challenged.status, StatusCode::OK, "{}", challenged.body);
    assert_eq!(challenged.body["twoFactorRedirect"], true);
    assert!(!challenged.has_session(), "{:?}", challenged.cookies);
    let challenge = challenged.cookie_header();

    // A wrong authenticator code does not finish the sign-in.
    let wrong = app
        .post(
            "/api/auth/two-factor/verify-totp",
            json!({ "code": "000000" }),
            Some(&challenge),
        )
        .await;
    assert!(!wrong.status.is_success(), "{}", wrong.body);
    assert!(!wrong.has_session());

    // A recovery code does, once.
    let verified = app
        .post(
            "/api/auth/two-factor/verify-backup-code",
            json!({ "code": codes[0] }),
            Some(&challenge),
        )
        .await;
    assert_eq!(verified.status, StatusCode::OK, "{}", verified.body);
    assert!(verified.has_session());
    let pair = verified.session_pair().to_owned();
    app.post("/api/auth/sign-out", json!({}), Some(&pair)).await;

    let challenged = app.sign_in(PASSWORD).await;
    assert_eq!(challenged.body["twoFactorRedirect"], true);
    let replay = app
        .post(
            "/api/auth/two-factor/verify-backup-code",
            json!({ "code": codes[0] }),
            Some(&challenged.cookie_header()),
        )
        .await;
    assert!(!replay.status.is_success(), "{}", replay.body);
    assert!(!replay.has_session());
}

#[tokio::test]
async fn passkey_register_options_use_the_base_url_host_despite_a_sub_path() {
    let app = App::new(Some("https://unseenarr.example.com/unseenarr")).await;
    app.seed_user().await;
    let signed_in = app.sign_in(PASSWORD).await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    let pair = signed_in.session_pair().to_owned();

    let reply = app
        .get("/api/auth/passkey/generate-register-options", Some(&pair))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["rp"]["id"], "unseenarr.example.com");
    assert_eq!(reply.body["rp"]["name"], "Unseenarr");
    assert!(
        reply.body["challenge"]
            .as_str()
            .is_some_and(|c| !c.is_empty())
    );

    let reply = app
        .get(
            "/api/auth/passkey/generate-authenticate-options",
            Some(&pair),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(
        reply.body["challenge"]
            .as_str()
            .is_some_and(|c| !c.is_empty())
    );
}

#[tokio::test]
async fn require_two_factor_all_blocks_the_api_until_enrolment() {
    let app = App::new(None).await;
    app.seed_user().await;
    let signed_in = app.sign_in(PASSWORD).await;
    let pair = signed_in.session_pair().to_owned();
    db::settings::set_string(&app.state.db, "auth.require_two_factor", "all")
        .await
        .unwrap();

    // `/me` stays reachable and says what is missing.
    let me = app.me(&pair).await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.body);
    assert_eq!(me.body["user"]["twoFactorRequired"], true);
    assert_eq!(me.body["user"]["twoFactorEnabled"], false);

    let blocked = app.get("/api/v1/users", Some(&pair)).await;
    assert_eq!(blocked.status, StatusCode::FORBIDDEN, "{}", blocked.body);
    assert_eq!(blocked.body["code"], "two_factor_required");

    // Enrolment runs on the library routes, which stay open.
    let (_, pair) = app.enrol_totp(&pair).await;
    let me = app.me(&pair).await;
    assert_eq!(
        me.body["user"]["twoFactorRequired"], false,
        "status {} body {}",
        me.status, me.body
    );
    let allowed = app.get("/api/v1/users", Some(&pair)).await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.body);
}

#[tokio::test]
async fn require_two_factor_owners_leaves_other_users_alone() {
    let app = App::new(None).await;
    app.seed_user().await;
    let (_, member_cookie) = app.create_member("member@example.com").await;
    let owner = app.sign_in(PASSWORD).await;
    let owner_pair = owner.session_pair().to_owned();

    db::settings::set_string(&app.state.db, "auth.require_two_factor", "owners")
        .await
        .unwrap();
    let me = app.me(&member_cookie).await;
    assert_eq!(me.body["user"]["twoFactorRequired"], false);
    let me = app.me(&owner_pair).await;
    assert_eq!(me.body["user"]["twoFactorRequired"], true);
    // The member is refused for the missing permission, not for 2FA.
    let reply = app.get("/api/v1/users", Some(&member_cookie)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body["code"], "forbidden");

    db::settings::set_string(&app.state.db, "auth.require_two_factor", "all")
        .await
        .unwrap();
    let me = app.me(&member_cookie).await;
    assert_eq!(me.body["user"]["twoFactorRequired"], true);
}

#[tokio::test]
async fn a_passkey_counts_as_a_second_factor_for_enforcement() {
    let app = App::new(None).await;
    let owner_id = app.seed_user().await;
    passkey::ActiveModel {
        id: Set("pk1".into()),
        name: Set(None),
        public_key: Set("key".into()),
        user_id: Set(owner_id),
        credential_id: Set("cred1".into()),
        counter: Set(0),
        device_type: Set("single_device".into()),
        backed_up: Set(false),
        transports: Set(None),
        created_at: Set(None),
        aaguid: Set(None),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::settings::set_string(&app.state.db, "auth.require_two_factor", "all")
        .await
        .unwrap();

    let signed_in = app.sign_in(PASSWORD).await;
    let pair = signed_in.session_pair().to_owned();
    let me = app.me(&pair).await;
    assert_eq!(me.body["user"]["twoFactorRequired"], false);
    let allowed = app.get("/api/v1/users", Some(&pair)).await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.body);
}

#[tokio::test]
async fn auth_settings_endpoint_round_trips_and_refuses_bad_values() {
    let app = App::new(None).await;
    app.seed_user().await;
    let (_, member_cookie) = app.create_member("member@example.com").await;
    let signed_in = app.sign_in(PASSWORD).await;
    let pair = signed_in.session_pair().to_owned();

    let reply = app.get("/api/v1/settings/auth", Some(&pair)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["requireTwoFactor"], "off");
    assert_eq!(reply.body["overridden"], json!([]));

    let reply = app
        .put(
            "/api/v1/settings/auth",
            json!({ "requireTwoFactor": "sometimes" }),
            Some(&pair),
        )
        .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.body
    );
    assert_eq!(reply.body["code"], "validation");
    let reply = app.get("/api/v1/settings/auth", Some(&pair)).await;
    assert_eq!(reply.body["requireTwoFactor"], "off");

    let reply = app
        .put(
            "/api/v1/settings/auth",
            json!({ "requireTwoFactor": "owners" }),
            Some(&pair),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["requireTwoFactor"], "owners");

    // Stored: `/me` now reports the Owner as required to enrol.
    let me = app.me(&pair).await;
    assert_eq!(me.body["user"]["twoFactorRequired"], true);

    let reply = app.get("/api/v1/settings/auth", Some(&member_cookie)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body["code"], "forbidden");
}

#[tokio::test]
async fn owner_assisted_reset_clears_enrolment_and_ends_sessions() {
    let app = App::new(None).await;
    app.seed_user().await;
    let (member_id, member_cookie) = app.create_member("member@example.com").await;
    let (_, member_cookie) = app.enrol_totp(&member_cookie).await;
    let owner = app.sign_in(PASSWORD).await;
    let owner_pair = owner.session_pair().to_owned();

    // A non-Owner with `users:manage` still may not reset anyone.
    let (manager_id, manager_cookie) = app.create_member("manager@example.com").await;
    let role = db::entities::roles::ActiveModel {
        name: Set("Manager".into()),
        is_owner: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::entities::role_permissions::ActiveModel {
        role_id: Set(role.id),
        permission: Set("users:manage".into()),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::entities::user_roles::ActiveModel {
        user_id: Set(manager_id.clone()),
        role_id: Set(role.id),
        all_libraries: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let refused = app
        .post(
            &format!("/api/v1/users/{member_id}/two-factor-reset"),
            json!({}),
            Some(&manager_cookie),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["code"], "owner_only");

    let reply = app
        .post(
            &format!("/api/v1/users/{member_id}/two-factor-reset"),
            json!({}),
            Some(&owner_pair),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["twoFactorEnabled"], false);
    let found = user::Entity::find_by_id(&member_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(found.two_factor_enabled, Some(true));
    let left = two_factor::Entity::find()
        .filter(two_factor::Column::UserId.eq(&member_id))
        .all(&app.state.db)
        .await
        .unwrap();
    assert!(left.is_empty());

    // The member's sessions are gone, and password sign-in no longer
    // challenges: the way back in is open.
    let me = app.me(&member_cookie).await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
    let back = app.sign_in_as("member@example.com", PASSWORD).await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_ne!(back.body["twoFactorRedirect"], true);
    assert!(back.has_session());

    let missing = app
        .post(
            "/api/v1/users/nope/two-factor-reset",
            json!({}),
            Some(&owner_pair),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
}
