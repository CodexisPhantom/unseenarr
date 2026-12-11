//! The `auth.require_two_factor` setting (docs/10-configuration.md,
//! docs/11-security.md, #325): who must have a second factor before the API
//! answers. A second factor is an enrolled authenticator app or a passkey.

use axum::Json;
use axum::extract::State;
use db::settings::set_string;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting key in the `settings` table.
pub const REQUIRE_TWO_FACTOR_KEY: &str = "auth.require_two_factor";

/// Who must have a second factor. `Off` is the default, so existing installs
/// keep working until an Owner turns enforcement on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RequireTwoFactor {
    #[default]
    Off,
    Owners,
    All,
}

impl RequireTwoFactor {
    /// Parses the stored or environment value. Anything else is `Off`, like
    /// the numeric settings fall back to their default (docs/10).
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "owners" => Self::Owners,
            "all" => Self::All,
            _ => Self::Off,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Owners => "owners",
            Self::All => "all",
        }
    }

    /// Whether the setting applies to a user at all.
    #[must_use]
    pub const fn applies_to(self, is_owner: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Owners => is_owner,
            Self::All => true,
        }
    }

    fn parse_checked(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "owners" => Some(Self::Owners),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "auth settings");
    Problem::internal()
}

/// The effective value: the environment wins over the table (docs/10).
pub async fn effective(state: &AppState) -> Result<RequireTwoFactor, Problem> {
    if let Some(raw) = state.settings_overrides.get(REQUIRE_TWO_FACTOR_KEY) {
        return Ok(RequireTwoFactor::parse(raw.expose()));
    }
    db::settings::get_string(&state.db, REQUIRE_TWO_FACTOR_KEY)
        .await
        .map(|stored| {
            stored.map_or(RequireTwoFactor::Off, |value| {
                RequireTwoFactor::parse(&value)
            })
        })
        .map_err(failed)
}

/// Whether this caller is blocked from the API until they set up a second
/// factor. API-key callers are exempt: a key is a machine credential with its
/// own scoped permissions, and companion tools cannot enrol (docs/11).
pub async fn required(state: &AppState, caller: &Caller) -> Result<bool, Problem> {
    if caller.api_key().is_some() {
        return Ok(false);
    }
    if !effective(state).await?.applies_to(caller.is_owner()) {
        return Ok(false);
    }
    db::users::has_second_factor(&state.db, caller.user_id())
        .await
        .map(|has| !has)
        .map_err(failed)
}

/// The auth settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthSettings {
    /// `off`, `owners` or `all`: who must have a second factor.
    require_two_factor: String,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthSettingsPatch {
    /// `off`, `owners` or `all`.
    require_two_factor: Option<String>,
}

const FIELDS: [(&str, &str); 1] = [("requireTwoFactor", REQUIRE_TWO_FACTOR_KEY)];

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!("Change {} in the environment instead.", key));
    problem
}

async fn current(state: &AppState) -> Result<AuthSettings, Problem> {
    Ok(AuthSettings {
        require_two_factor: effective(state).await?.as_str().to_owned(),
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The auth settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/auth",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = AuthSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_auth(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<AuthSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the auth settings. Turning enforcement on does not lock anyone
/// out: the sign-in enrolment routes and `GET /api/v1/me` stay reachable, so
/// an unenrolled user can still set up a second factor (docs/11-security.md).
#[utoipa::path(
    put,
    path = "/api/v1/settings/auth",
    tag = "settings",
    request_body = AuthSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = AuthSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_auth(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<AuthSettingsPatch>,
) -> Result<Json<AuthSettings>, Problem> {
    if body.require_two_factor.is_some()
        && state.settings_overrides.contains(REQUIRE_TWO_FACTOR_KEY)
    {
        return Err(overridden(REQUIRE_TWO_FACTOR_KEY));
    }

    let before = current(&state).await?;
    if let Some(value) = &body.require_two_factor {
        let parsed = RequireTwoFactor::parse_checked(value).ok_or_else(|| {
            Problem::validation("requireTwoFactor", "must be `off`, `owners` or `all`")
        })?;
        set_string(&state.db, REQUIRE_TWO_FACTOR_KEY, parsed.as_str())
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new().field(
        "requireTwoFactor",
        before.require_two_factor.clone(),
        after.require_two_factor.clone(),
    );
    let event = Event::new("setting.updated")
        .target("setting", "auth")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_applies_to() {
        assert_eq!(RequireTwoFactor::parse("off"), RequireTwoFactor::Off);
        assert_eq!(
            RequireTwoFactor::parse(" Owners "),
            RequireTwoFactor::Owners
        );
        assert_eq!(RequireTwoFactor::parse("ALL"), RequireTwoFactor::All);
        assert_eq!(RequireTwoFactor::parse("nonsense"), RequireTwoFactor::Off);
        assert_eq!(
            RequireTwoFactor::parse_checked("all"),
            Some(RequireTwoFactor::All)
        );
        assert_eq!(RequireTwoFactor::parse_checked("nonsense"), None);
        assert!(!RequireTwoFactor::Off.applies_to(true));
        assert!(RequireTwoFactor::Owners.applies_to(true));
        assert!(!RequireTwoFactor::Owners.applies_to(false));
        assert!(RequireTwoFactor::All.applies_to(false));
    }
}
