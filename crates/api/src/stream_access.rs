//! Live identity and grant checks for open SSE streams.

use std::collections::BTreeSet;
use std::time::Duration;

use tokio::time::Instant;
use unseenarr_core::permission::{EffectivePermissions, Permission};

use crate::auth::Policy;

/// How often an open stream re-checks the database for a disabled account, a
/// revoked session or API key, and changed grants.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// The caller behind one open stream, with cached grants and the next time
/// the database is checked again.
pub(crate) struct LiveAccess {
    db: db::DatabaseConnection,
    policy: Policy,
    user_id: String,
    api_key: Option<i32>,
    session_id: Option<String>,
    permissions: Option<EffectivePermissions>,
    key_permissions: Option<BTreeSet<String>>,
    next_revocation_check: Instant,
}

impl LiveAccess {
    pub(crate) fn new(
        db: db::DatabaseConnection,
        policy: Policy,
        user_id: String,
        api_key: Option<i32>,
        session_id: Option<String>,
    ) -> Self {
        Self {
            db,
            policy,
            user_id,
            api_key,
            session_id,
            permissions: None,
            key_permissions: None,
            next_revocation_check: Instant::now(),
        }
    }

    pub(crate) fn user_id(&self) -> &str {
        &self.user_id
    }

    pub(crate) fn api_key(&self) -> Option<i32> {
        self.api_key
    }

    pub(crate) fn has_credential(&self) -> bool {
        self.session_id.is_some() || self.api_key.is_some()
    }

    pub(crate) fn next_revocation_check(&self) -> Instant {
        self.next_revocation_check
    }

    pub(crate) fn permissions(&self) -> Option<&EffectivePermissions> {
        self.permissions.as_ref()
    }

    /// Reloads the live grants. Returns false when the account can no longer
    /// receive events at all.
    pub(crate) async fn refresh(&mut self) -> bool {
        match db::access::grants_of_user(&self.db, &self.user_id).await {
            Ok(grants) if grants.disabled => {
                self.permissions = None;
                false
            }
            Ok(grants) => {
                self.permissions = Some(EffectivePermissions::from_scoped(
                    grants.is_owner,
                    grants.scoped_permissions,
                ));
                true
            }
            Err(error) => {
                tracing::error!(%error, user = %self.user_id, "failed to load SSE permissions");
                false
            }
        }
    }

    /// Checks that the identity behind the stream is still valid right now:
    /// the account is enabled and the API key, when one authenticated the
    /// stream, is still live and still owned by the same user.
    pub(crate) async fn revoked(&mut self) -> bool {
        if self.policy.is_disabled(&self.user_id) {
            return true;
        }
        if !self.has_credential() {
            return false;
        }
        if Instant::now() < self.next_revocation_check {
            return false;
        }
        self.next_revocation_check = Instant::now() + CHECK_INTERVAL;
        self.identity_invalid().await
    }

    /// The same identity check without the timer throttle.
    pub(crate) async fn revoked_now(&mut self) -> bool {
        if self.policy.is_disabled(&self.user_id) {
            return true;
        }
        if !self.has_credential() {
            return false;
        }
        self.next_revocation_check = Instant::now() + CHECK_INTERVAL;
        self.identity_invalid().await
    }

    async fn identity_invalid(&mut self) -> bool {
        // The in-memory set above covers a disable through the users API.
        // The database flag also covers one set directly, which that set
        // never sees (#319).
        match db::users::is_disabled(&self.db, &self.user_id).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%error, user = %self.user_id, "failed to load SSE disabled flag");
                return true;
            }
        }
        if let Some(id) = &self.session_id {
            use better_auth::seaorm::sea_orm::EntityTrait;

            match db::auth_schema::session::Entity::find_by_id(id)
                .one(&self.db)
                .await
            {
                Ok(Some(session))
                    if session.user_id == self.user_id
                        && session.expires_at > chrono::Utc::now() => {}
                Ok(_) => return true,
                Err(error) => {
                    tracing::error!(%error, session = %id, "failed to load SSE session");
                    return true;
                }
            }
        }
        let Some(id) = self.api_key else {
            return false;
        };
        match db::api_keys::find(&self.db, id).await {
            Ok(Some(key)) => key.user_id != self.user_id,
            Ok(None) => true,
            Err(error) => {
                tracing::error!(%error, key = id, "failed to load SSE API key");
                true
            }
        }
    }

    /// The permissions the API key narrows the user's grants to, if any.
    pub(crate) async fn key_permissions(&mut self) -> Option<&BTreeSet<String>> {
        let id = self.api_key?;
        if self.key_permissions.is_none() {
            self.key_permissions = Some(match db::api_keys::find(&self.db, id).await {
                Ok(Some(key)) => key.permissions,
                Ok(None) => BTreeSet::new(),
                Err(error) => {
                    tracing::error!(%error, key = id, "failed to load SSE API key");
                    BTreeSet::new()
                }
            });
        }
        self.key_permissions.as_ref()
    }

    /// Reloads grants and API key permissions, then checks `permission`.
    pub(crate) async fn holds_live(&mut self, permission: Permission) -> bool {
        if !self.refresh().await {
            return false;
        }
        let allowed = self
            .permissions
            .as_ref()
            .is_some_and(|permissions| permissions.has(permission));
        if !allowed {
            return false;
        }
        if self.api_key.is_some() {
            self.key_permissions = None;
            let Some(key) = self.key_permissions().await else {
                return false;
            };
            return key.contains(permission.as_str());
        }
        true
    }
}
