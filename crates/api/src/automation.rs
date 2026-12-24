//! The automation pause setting (docs/10-configuration.md, #585). While
//! paused, automatic searches and RSS are skipped; manual searches still run.

use crate::AppState;
use crate::error::Problem;

/// Setting key in the `settings` table. Off by default.
pub const PAUSED_KEY: &str = "automation.paused";

fn parse_paused(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

/// Whether automatic searches and RSS are paused: the environment override
/// wins over the settings table, which wins over the default `false`.
pub async fn paused(state: &AppState) -> bool {
    if let Some(raw) = state.settings_overrides.get(PAUSED_KEY) {
        return parse_paused(raw.expose());
    }
    db::settings::get_bool(&state.db, PAUSED_KEY)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "automation.paused setting");
            None
        })
        .unwrap_or(false)
}

/// The setting view reads through here so a database failure is an internal
/// error instead of silently reading as not paused.
pub(crate) async fn paused_checked(state: &AppState) -> Result<bool, Problem> {
    if let Some(raw) = state.settings_overrides.get(PAUSED_KEY) {
        return Ok(parse_paused(raw.expose()));
    }
    db::settings::get_bool(&state.db, PAUSED_KEY)
        .await
        .map(|stored| stored.unwrap_or(false))
        .map_err(|error| {
            tracing::error!(%error, "automation.paused setting");
            Problem::internal()
        })
}

#[cfg(test)]
mod tests {
    use super::parse_paused;

    #[test]
    fn pause_values_are_case_insensitive_booleans() {
        for value in ["true", " TRUE ", "1", "yes", "on"] {
            assert!(parse_paused(value), "{value}");
        }
        for value in ["false", "0", "no", "off", "", "other"] {
            assert!(!parse_paused(value), "{value}");
        }
    }
}
