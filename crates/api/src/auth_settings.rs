//! The `auth.require_two_factor` setting (docs/10-configuration.md,
//! docs/11-security.md, #325): who must have a second factor before the API
//! answers. A second factor is an enrolled authenticator app or a passkey.
//! The `auth.session_days` setting (#318) sets the sliding session lifetime
//! and is read once at startup when the auth instance is built.

use axum::Json;
use axum::extract::State;
use better_auth::seaorm::sea_orm::DbErr;
use db::settings::{set_i64, set_string};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting key in the `settings` table.
pub const REQUIRE_TWO_FACTOR_KEY: &str = "auth.require_two_factor";
/// Setting key for the sliding session lifetime, in days.
pub const SESSION_DAYS_KEY: &str = "auth.session_days";
/// Default session lifetime in days.
pub const DEFAULT_SESSION_DAYS: i64 = 30;
/// Longest accepted session lifetime in days.
pub const MAX_SESSION_DAYS: i64 = 3650;

fn valid_session_days(days: i64) -> bool {
    (1..=MAX_SESSION_DAYS).contains(&days)
}

fn parse_session_days(raw: &str) -> Option<i64> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|&days| valid_session_days(days))
}

/// Resolves `auth.session_days` from `UNSEENARR_SETTING_AUTH_SESSION_DAYS`,
/// the `settings` table, or [`DEFAULT_SESSION_DAYS`]. Invalid values fall back
/// to the default with a warning.
pub async fn load_session_days(
    db: &db::DatabaseConnection,
    overrides: &db::settings::Overrides,
) -> Result<i64, DbErr> {
    if let Some(raw) = overrides.get(SESSION_DAYS_KEY) {
        let parsed = parse_session_days(raw.expose());
        if parsed.is_none() {
            tracing::warn!(
                key = SESSION_DAYS_KEY,
                "invalid auth.session_days override, using default"
            );
        }
        return Ok(parsed.unwrap_or(DEFAULT_SESSION_DAYS));
    }
    match db::settings::get_i64(db, SESSION_DAYS_KEY).await? {
        Some(days) if valid_session_days(days) => Ok(days),
        Some(_) => {
            tracing::warn!(
                key = SESSION_DAYS_KEY,
                "auth.session_days out of range, using default"
            );
            Ok(DEFAULT_SESSION_DAYS)
        }
        None => Ok(DEFAULT_SESSION_DAYS),
    }
}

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
    /// Days a session lasts, sliding. A change applies after a restart.
    session_days: i64,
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
    /// Session lifetime in days (1 to 3650). Applies after a restart.
    session_days: Option<i64>,
}

const FIELDS: [(&str, &str); 2] = [
    ("requireTwoFactor", REQUIRE_TWO_FACTOR_KEY),
    ("sessionDays", SESSION_DAYS_KEY),
];

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "Change {} in the environment instead.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

async fn effective_session_days(state: &AppState) -> Result<i64, Problem> {
    load_session_days(&state.db, &state.settings_overrides)
        .await
        .map_err(failed)
}

async fn current(state: &AppState) -> Result<AuthSettings, Problem> {
    Ok(AuthSettings {
        require_two_factor: effective(state).await?.as_str().to_owned(),
        session_days: effective_session_days(state).await?,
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
    if body.session_days.is_some() && state.settings_overrides.contains(SESSION_DAYS_KEY) {
        return Err(overridden(SESSION_DAYS_KEY));
    }
    if let Some(value) = body.session_days
        && !valid_session_days(value)
    {
        return Err(Problem::validation(
            "sessionDays",
            "must be between 1 and 3650",
        ));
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
    if let Some(value) = body.session_days {
        set_i64(&state.db, SESSION_DAYS_KEY, value)
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field(
            "requireTwoFactor",
            before.require_two_factor.clone(),
            after.require_two_factor.clone(),
        )
        .field("sessionDays", before.session_days, after.session_days);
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
    fn session_days_parsing_accepts_only_days_in_range() {
        assert_eq!(parse_session_days("1"), Some(1));
        assert_eq!(parse_session_days(" 30 "), Some(DEFAULT_SESSION_DAYS));
        assert_eq!(parse_session_days("3650"), Some(MAX_SESSION_DAYS));
        for bad in ["0", "-1", "3651", "", "abc", "1.5"] {
            assert_eq!(parse_session_days(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn session_days_resolution_prefers_the_override_and_falls_back() {
        use db::settings::{Overrides, set_i64};

        let (db, _dir) = db::testing::temp_db().await;
        let none = Overrides::default();
        assert_eq!(
            load_session_days(&db, &none).await.unwrap(),
            DEFAULT_SESSION_DAYS
        );

        set_i64(&db, SESSION_DAYS_KEY, 7).await.unwrap();
        assert_eq!(load_session_days(&db, &none).await.unwrap(), 7);

        let overridden =
            Overrides::from_vars([(Overrides::var_name(SESSION_DAYS_KEY), "12".to_owned())]);
        assert_eq!(load_session_days(&db, &overridden).await.unwrap(), 12);

        for invalid in [0, -1, MAX_SESSION_DAYS + 1] {
            set_i64(&db, SESSION_DAYS_KEY, invalid).await.unwrap();
            assert_eq!(
                load_session_days(&db, &none).await.unwrap(),
                DEFAULT_SESSION_DAYS,
                "{invalid}"
            );
        }

        let invalid_override =
            Overrides::from_vars([(Overrides::var_name(SESSION_DAYS_KEY), "0".to_owned())]);
        assert_eq!(
            load_session_days(&db, &invalid_override).await.unwrap(),
            DEFAULT_SESSION_DAYS
        );
    }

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
