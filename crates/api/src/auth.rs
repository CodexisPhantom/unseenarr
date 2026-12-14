//! Better Auth RS, mounted at `/api/auth` (ADR 0006, docs/11-security.md).

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::AppState;
use crate::base_path;
use async_trait::async_trait;
use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use better_auth::middleware::{RateLimitConfig, RateLimitStorageKind};
use better_auth::plugins::endpoint_context::EndpointContext;
use better_auth::plugins::user_admission::{
    UserValidationAction, UserValidationData, UserValidationRejection, ValidateUserInfo,
};
use better_auth::plugins::{
    EmailPasswordPlugin, PasskeyPlugin, SessionManagementPlugin, TwoFactorPlugin,
};
use better_auth::seaorm::sea_orm::{ConnectionTrait, DbErr, Statement};
use better_auth::seaorm::{DatabaseHookUpdate, SeaOrmHookContext, SeaOrmHooks, SeaOrmStore};
use better_auth::{
    Argon2PasswordHasher, AuthConfig, AuthError, AuthResult, BetterAuth, FieldMap, database_hooks,
};
use db::DatabaseConnection;
use db::auth_schema::{AppAuthSchema, AppPluginSchema};
use hkdf::Hkdf;
use sha2::Sha256;

pub type Auth = Arc<BetterAuth<AppAuthSchema>>;

/// Session lifetime, sliding. The setting `auth.session_days`
/// (docs/10-configuration.md) replaces this constant when settings exist.
const SESSION_DAYS: i64 = 30;

/// docs/11-security.md. Set before the first user exists.
const PASSWORD_MIN_LENGTH: usize = 10;

/// Shortest accepted root secret, in characters. The generated secret file
/// holds 64 hex characters. A shorter `UNSEENARR_SECRET` would derive the
/// signing key and the integration secret key from too little material.
pub const SECRET_MIN_LENGTH: usize = 32;

/// Fewest different characters in an accepted root secret. Length alone
/// passes a repeated value such as 32 copies of one character. That value
/// holds almost no entropy, so the count of different characters has its
/// own floor. A random 64 character hex value clears it.
pub const SECRET_MIN_DISTINCT: usize = 10;

/// Admission rules that the library asks at request time.
///
/// The state is in memory: the callbacks run inside the auth transaction,
/// and a query on our `DatabaseConnection` from there waits for the single
/// SQLite connection and times out (ADR 0006).
#[derive(Clone, Default)]
pub struct Policy {
    /// Email address admitted for the next sign-up, normalized. `None`
    /// closes sign-up. A sign-up for another address is refused and leaves
    /// the admission in place for the sign-up it was opened for.
    admitted_signup: Arc<RwLock<Option<String>>>,
    owner_setup: Arc<AtomicBool>,
    disabled: Arc<RwLock<HashSet<String>>>,
    /// Serializes user creation. Internal creation holds it while it runs
    /// the library sign-up in process, and the public auth router takes it
    /// for a sign-up request, so a direct request cannot run between an
    /// admission and the sign-up that admission was opened for.
    signup: Arc<tokio::sync::Mutex<()>>,
}

impl Policy {
    /// Lets one user creation pass, for `email` only. Public sign-up is
    /// closed otherwise. The caller holds [`Policy::signup_lock`] while the
    /// creation runs, and calls [`Policy::deny_signup`] afterwards.
    pub fn admit_next_signup(&self, email: &str) {
        *self.admitted_signup.write().unwrap() = Some(normalized_email(email));
    }

    /// First-run setup: the next user creation for `email` passes and its
    /// first session assigns the Owner role, in the sign-up transaction.
    /// The caller holds the setup lock and the sign-up lock, and calls
    /// [`Policy::end_owner_setup`] afterwards.
    pub fn begin_owner_setup(&self, email: &str) {
        self.owner_setup.store(true, Ordering::SeqCst);
        self.admit_next_signup(email);
    }

    /// Closes the admission that [`Policy::admit_next_signup`] opened, also
    /// when the sign-up failed before using it.
    pub fn deny_signup(&self) {
        *self.admitted_signup.write().unwrap() = None;
    }

    /// Closes what [`Policy::begin_owner_setup`] opened, also when the
    /// sign-up failed before using it.
    pub fn end_owner_setup(&self) {
        self.owner_setup.store(false, Ordering::SeqCst);
        self.deny_signup();
    }

    /// Stops new sessions for this user. The users API (#36) also deletes the
    /// existing sessions with `session_manager().revoke_all_user_sessions`,
    /// and loads this set from the `disabled` column (#28) at startup.
    pub fn disable(&self, user_id: &str) {
        self.disabled.write().unwrap().insert(user_id.to_owned());
    }

    /// Held while the users API or first-run setup creates a user through
    /// the library's sign-up. The internal request runs on a router built
    /// in process, without [`serialize_signup`], so it does not take this
    /// lock a second time.
    pub fn signup_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.signup
    }

    /// Lets the user sign in again.
    pub fn enable(&self, user_id: &str) {
        self.disabled.write().unwrap().remove(user_id);
    }

    /// Whether the account was disabled since the process started. Open
    /// streams consult this so they stop without waiting for a new request.
    #[must_use]
    pub fn is_disabled(&self, user_id: &str) -> bool {
        self.disabled.read().unwrap().contains(user_id)
    }
}

/// The form sign-up validation compares and stores: the library lowercases
/// the address, and surrounding space never reaches an account.
fn normalized_email(email: &str) -> String {
    email.trim().to_lowercase()
}

#[async_trait]
impl ValidateUserInfo<AppAuthSchema> for Policy {
    async fn validate(
        &self,
        data: &UserValidationData,
        _context: &EndpointContext<'_, AppAuthSchema>,
    ) -> AuthResult<Option<UserValidationRejection>> {
        if data.source.action != UserValidationAction::CreateUser {
            return Ok(None);
        }
        // Compare and consume under one write lock. A sign-up for a
        // different address is refused without consuming the admission, so
        // it cannot steal the sign-up the admission was opened for.
        let mut admitted = self.admitted_signup.write().unwrap();
        let email = data
            .user
            .get("email")
            .and_then(|value| value.as_str())
            .map(normalized_email);
        if admitted.is_some() && *admitted == email {
            *admitted = None;
            return Ok(None);
        }
        Ok(Some(UserValidationRejection::new("signup_closed")))
    }
}

/// Serializes public sign-up requests with internal user creation.
///
/// Internal creation in the users API and in first-run setup holds
/// [`Policy::signup_lock`] and runs the library sign-up on a router built
/// in process. That router has no layer, so it never waits here. A direct
/// request to the public auth router waits for the lock instead. It then
/// reaches validation after the admission was consumed or closed, so it
/// cannot take the admission for itself.
pub async fn serialize_signup(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::POST && request.uri().path().ends_with("/sign-up/email") {
        let _guard = state.policy.signup_lock().lock().await;
        return next.run(request).await;
    }
    next.run(request).await
}

#[database_hooks]
impl SeaOrmHooks<AppAuthSchema> for Policy {
    /// Covers every sign-in method: without a session there is no sign-in.
    ///
    /// During the first-run setup, the session of the new user is created in
    /// the sign-up transaction, after the user row. The Owner role is
    /// assigned there, so the user and the role commit together or not at
    /// all (docs/15-permissions.md, "First run").
    async fn before_create_session(
        &self,
        session: &mut FieldMap,
        ctx: &SeaOrmHookContext<'_, AppAuthSchema>,
    ) -> AuthResult<DatabaseHookUpdate<FieldMap>> {
        let user_id = session
            .get("userId")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if self.disabled.read().unwrap().contains(user_id) {
            return Ok(DatabaseHookUpdate::Cancel);
        }
        if self.owner_setup.swap(false, Ordering::SeqCst) {
            let tx = ctx.tx.ok_or_else(|| {
                AuthError::internal("owner setup outside the sign-up transaction")
            })?;
            assign_first_owner(tx, user_id).await?;
        }
        Ok(DatabaseHookUpdate::Continue)
    }
}

/// Gives `user_id` the Owner role, and fails unless it is the only user.
/// A failure rolls back the sign-up transaction.
async fn assign_first_owner(tx: &impl ConnectionTrait, user_id: &str) -> AuthResult<()> {
    let fail = |error: DbErr| AuthError::internal(format!("owner setup: {error}"));
    let backend = tx.get_database_backend();
    let users = tx
        .query_one_raw(Statement::from_string(
            backend,
            r#"SELECT count(*) AS n FROM "user""#,
        ))
        .await
        .map_err(fail)?
        .map(|row| row.try_get::<i64>("", "n"))
        .transpose()
        .map_err(fail)?;
    if users != Some(1) {
        return Err(AuthError::internal("owner setup: a user already exists"));
    }
    let inserted = tx
        .execute_raw(Statement::from_sql_and_values(
            backend,
            "INSERT INTO user_roles (user_id, role_id) SELECT ?, id FROM roles WHERE is_owner = 1",
            [user_id.into()],
        ))
        .await
        .map_err(fail)?;
    if inserted.rows_affected() != 1 {
        return Err(AuthError::internal("owner setup: no Owner role"));
    }
    Ok(())
}

/// Builds the auth instance on the migrated database. `secret` is the root
/// secret from [`load_secret`]; `base_url` is `UNSEENARR_BASE_URL`.
/// `trusted_proxies` is `UNSEENARR_TRUSTED_PROXIES`: the library then keys
/// the rate limiter (and session IP) on the rightmost untrusted
/// `X-Forwarded-For` entry behind those proxies, like the audit log.
pub async fn build(
    db: DatabaseConnection,
    secret: &str,
    base_url: Option<&str>,
    trusted_proxies: &[ipnet::IpNet],
) -> AuthResult<(Auth, Policy)> {
    let mut config = AuthConfig::new(signing_key(secret))
        .session_expires_in(chrono::Duration::days(SESSION_DAYS))
        .password_min_length(PASSWORD_MIN_LENGTH);
    // Set explicitly: the library otherwise decides from `NODE_ENV`.
    // Parse the scheme instead of matching the raw string. A valid URL can
    // use an uppercase scheme, and a caller can pass an invalid string.
    let parsed_base_url = base_url.and_then(|url| url::Url::parse(url).ok());
    config.advanced.use_secure_cookies = Some(
        parsed_base_url
            .as_ref()
            .is_some_and(|url| url.scheme() == "https"),
    );
    config.advanced.ip_address.trusted_proxies =
        trusted_proxies.iter().map(ToString::to_string).collect();
    if let Some(origin) = base_url.and_then(base_path::origin) {
        config = config.base_url(origin);
    }

    let policy = Policy::default();
    let store = SeaOrmStore::<AppAuthSchema>::new(config.clone(), db)
        .hook(policy.clone())
        .with_plugin_schema::<AppPluginSchema>();
    let (rp_id, origin) = passkey_relying_party(base_url);
    let passkey = match origin {
        Some(origin) => PasskeyPlugin::new()
            .rp_id(rp_id)
            .rp_name("Unseenarr")
            .origin(origin),
        None => PasskeyPlugin::new().rp_id(rp_id).rp_name("Unseenarr"),
    };
    let auth = BetterAuth::<AppAuthSchema>::new(config)
        .store(store)
        // On explicitly, with database counters: the library default follows
        // `NODE_ENV`, which nothing sets (#316). Sign-in keeps the library
        // rule (3 per 10 seconds); sign-up gets a wider window because it is
        // closed by `Policy` and only admitted sign-ups (first-run setup,
        // admin-created users) legitimately arrive in bursts.
        .rate_limit(
            RateLimitConfig::new()
                .enabled(true)
                .storage(RateLimitStorageKind::Database)
                .endpoint("/sign-in/email", Duration::from_secs(10), 3.0)
                .endpoint("/sign-up/email", Duration::from_secs(60), 20.0),
        )
        .validate_user_info(Arc::new(policy.clone()))
        .plugin(
            // Sign-up stays enabled in the library; `Policy` closes it,
            // admits one named email at a time, and `serialize_signup`
            // takes the sign-up lock for public requests (#321).
            EmailPasswordPlugin::new()
                .password_min_length(PASSWORD_MIN_LENGTH)
                .password_hasher(Arc::new(Argon2PasswordHasher)),
        )
        .plugin(SessionManagementPlugin::new())
        .plugin(TwoFactorPlugin::new())
        .plugin(passkey)
        .build()
        .await?;
    Ok((Arc::new(auth), policy))
}

/// The WebAuthn relying party: the host of `UNSEENARR_BASE_URL` and its origin.
///
/// A sub-path in the base URL never reaches the relying party: the RP ID is
/// the host alone and the origin is scheme, host and port. WebAuthn binds
/// credentials to that origin, so the same passkeys keep working whether the
/// app is served at the root or under a prefix (#325).
///
/// Without a base URL the library takes the RP ID from the auth config (and
/// fails when that is unset) and accepts the request's `Origin` header.
fn passkey_relying_party(base_url: Option<&str>) -> (String, Option<String>) {
    let Some(url) = base_url.and_then(|url| url::Url::parse(url).ok()) else {
        return (String::new(), None);
    };
    let rp_id = url.host_str().unwrap_or_default().to_owned();
    (rp_id, Some(url.origin().ascii_serialization()))
}

/// Refuses a root secret shorter than [`SECRET_MIN_LENGTH`] characters,
/// or one with fewer than [`SECRET_MIN_DISTINCT`] different characters.
fn check_secret(secret: &str) -> io::Result<()> {
    if secret.chars().count() < SECRET_MIN_LENGTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the root secret must be at least {SECRET_MIN_LENGTH} characters long. Set a longer UNSEENARR_SECRET or replace the secret file with a random value."
            ),
        ));
    }
    let distinct = secret.chars().collect::<HashSet<_>>().len();
    if distinct < SECRET_MIN_DISTINCT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the root secret must contain at least {SECRET_MIN_DISTINCT} different characters. Set a random UNSEENARR_SECRET of at least {SECRET_MIN_LENGTH} characters or replace the secret file with a random value."
            ),
        ));
    }
    Ok(())
}

/// The root secret: `UNSEENARR_SECRET` when set, else the file `secret` in the
/// data directory, created with a random value on first run. A value from
/// either source must hold at least [`SECRET_MIN_LENGTH`] characters and
/// at least [`SECRET_MIN_DISTINCT`] different characters. The one exception
/// is an empty environment value, which counts as unset.
pub fn load_secret(env: Option<String>, data_dir: &Path) -> io::Result<String> {
    if let Some(secret) = env.filter(|secret| !secret.is_empty()) {
        check_secret(&secret)?;
        return Ok(secret);
    }
    let path = data_dir.join("secret");
    match fs::read_to_string(&path) {
        Ok(secret) => {
            let secret = secret.trim().to_owned();
            check_secret(&secret)?;
            Ok(secret)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let secret = hex(&rand::random::<[u8; 32]>());
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&path)?.write_all(secret.as_bytes())?;
            Ok(secret)
        }
        Err(error) => Err(error),
    }
}

/// The auth signing key, derived from the root secret so that it differs
/// from the key that encrypts integration secrets (docs/11-security.md).
fn signing_key(secret: &str) -> String {
    let mut key = [0; 32];
    Hkdf::<Sha256>::new(None, secret.as_bytes())
        .expand(b"unseen auth signing key v1", &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    hex(&key)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 32 characters and more, the shortest accepted root secret.
    const LONG_SECRET: &str = "from-the-environment-0123456789ab";

    #[test]
    fn secret_from_the_environment_wins_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let secret = load_secret(Some(LONG_SECRET.into()), dir.path()).unwrap();
        assert_eq!(secret, LONG_SECRET);
        assert!(!dir.path().join("secret").exists());
    }

    #[test]
    fn short_secret_from_the_environment_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // One character, a short word, and one character under the minimum.
        for short in ["x", "from-env", "0123456789012345678901234567890"] {
            assert!(short.chars().count() < SECRET_MIN_LENGTH, "{short}");
            let error = load_secret(Some(short.into()), dir.path()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{short}");
            assert!(error.to_string().contains("32"), "{error}");
            assert!(!error.to_string().contains('\\'), "{error}");
        }
        assert!(!dir.path().join("secret").exists());
        // Exactly the minimum length passes, with enough different
        // characters to clear the distinct floor too.
        let exact = "3f9a1c7e05b84d2a6c9e17f04b8d53a6";
        assert_eq!(exact.chars().count(), SECRET_MIN_LENGTH);
        assert_eq!(load_secret(Some(exact.into()), dir.path()).unwrap(), exact);
    }

    #[test]
    fn short_secret_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret"), "too short\n").unwrap();
        let error = load_secret(None, dir.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("32"), "{error}");
    }

    #[test]
    fn repeated_secret_from_the_environment_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // Each value clears the length minimum. Each one uses too few
        // different characters: one repeated character at the minimum
        // length and past it, a repeated word, and nine characters in
        // rotation.
        let weak = [
            "a".repeat(SECRET_MIN_LENGTH),
            "a".repeat(64),
            "password".repeat(4),
            "a9Kmz2QLpa9Kmz2QLpa9Kmz2QLpa9Kmz".to_owned(),
        ];
        for value in &weak {
            assert!(value.chars().count() >= SECRET_MIN_LENGTH, "{value}");
            let error = load_secret(Some(value.clone()), dir.path()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{value}");
            assert!(error.to_string().contains("different"), "{error}");
            assert!(error.to_string().contains("10"), "{error}");
        }
        assert!(!dir.path().join("secret").exists());
    }

    #[test]
    fn repeated_secret_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret"), "a".repeat(40)).unwrap();
        let error = load_secret(None, dir.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("different"), "{error}");
    }

    #[test]
    fn normalized_email_trims_and_lowercases() {
        assert_eq!(
            normalized_email("  Owner@Example.COM "),
            "owner@example.com"
        );
    }

    #[test]
    fn secret_file_is_created_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_secret(None, dir.path()).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(
            fs::read_to_string(dir.path().join("secret")).unwrap(),
            first
        );
        // An empty variable counts as absent.
        assert_eq!(load_secret(Some(String::new()), dir.path()).unwrap(), first);
        assert_ne!(
            load_secret(None, tempfile::tempdir().unwrap().path()).unwrap(),
            first
        );
    }

    #[test]
    fn secret_file_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("secret")).unwrap();
        assert!(load_secret(None, dir.path()).is_err());
    }

    #[test]
    fn passkey_relying_party_ignores_a_sub_path() {
        assert_eq!(
            passkey_relying_party(Some("https://unseenarr.example.com/unseenarr")),
            (
                "unseenarr.example.com".to_owned(),
                Some("https://unseenarr.example.com".to_owned())
            )
        );
        assert_eq!(
            passkey_relying_party(Some("https://unseenarr.example.com/apps/unseenarr/")),
            (
                "unseenarr.example.com".to_owned(),
                Some("https://unseenarr.example.com".to_owned())
            )
        );
        // The port stays in the origin but never in the RP ID.
        assert_eq!(
            passkey_relying_party(Some("http://localhost:7979/unseenarr")),
            (
                "localhost".to_owned(),
                Some("http://localhost:7979".to_owned())
            )
        );
        assert_eq!(passkey_relying_party(None), (String::new(), None));
        assert_eq!(
            passkey_relying_party(Some("not a url")),
            (String::new(), None)
        );
    }

    #[test]
    fn signing_key_is_stable_and_differs_from_the_root_secret() {
        assert_eq!(signing_key("root"), signing_key("root"));
        assert_ne!(signing_key("root"), signing_key("other"));
        assert_ne!(signing_key("root"), "root");
        assert_eq!(signing_key("root").len(), 64);
    }
}
