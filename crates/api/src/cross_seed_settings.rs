//! Cross-seed settings (issue #747, docs/10-configuration.md).
//!
//! The master switch, target indexers, search categories, qBittorrent tag and
//! scan interval live here. Target indexers are stored on the indexer rows as
//! `enable_cross_seed`, so the indexer form and this section share one flag.

use axum::Json;
use axum::extract::State;
use db::settings::{set_bool, set_i64, set_string};
use serde::{Deserialize, Serialize};
use unseenarr_core::indexer;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Master switch for cross-seeding. While off, no searches or scans start
/// and existing torrents are left alone.
pub const ENABLED_KEY: &str = "cross_seed.enabled";
/// Comma-separated Torznab category ids used for cross-seed searches.
pub const CATEGORIES_KEY: &str = "cross_seed.categories";
/// Tag put on a torrent added as a cross-seed.
pub const TAG_KEY: &str = "cross_seed.tag";
/// Hours between scheduled cross-seed scans.
pub const SCAN_INTERVAL_KEY: &str = "tasks.cross_seed_scan_interval_hours";
/// Default of [`ENABLED_KEY`]. At least one target indexer is still needed.
pub const DEFAULT_ENABLED: bool = true;
/// Default of [`TAG_KEY`].
pub const DEFAULT_TAG: &str = "cross-seed";
/// Default of [`SCAN_INTERVAL_KEY`], matching the six-hour slow scan.
pub const DEFAULT_SCAN_INTERVAL_HOURS: i64 = 6;
/// Smallest scan interval, in hours.
pub const MIN_SCAN_INTERVAL_HOURS: i64 = 1;
/// Largest scan interval, in hours.
pub const MAX_SCAN_INTERVAL_HOURS: i64 = 8760;
const MAX_TAG_LEN: usize = 64;
const MAX_CATEGORIES: usize = 100;
const MAX_CATEGORY_ID: i32 = 1_000_000;

const FIELDS: [(&str, &str); 4] = [
    ("enabled", ENABLED_KEY),
    ("categories", CATEGORIES_KEY),
    ("tag", TAG_KEY),
    ("scanIntervalHours", SCAN_INTERVAL_KEY),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "cross-seed settings");
    Problem::internal()
}

fn parse_categories_text(raw: &str) -> Vec<i32> {
    raw.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match entry.parse::<i32>() {
            Ok(id) if (0..=MAX_CATEGORY_ID).contains(&id) => Some(id),
            Ok(id) => {
                tracing::warn!(entry, id, "ignoring an out-of-range cross-seed category");
                None
            }
            Err(_) => {
                tracing::warn!(entry, "ignoring a cross-seed category that is not a number");
                None
            }
        })
        .collect()
}

fn format_categories(categories: &[i32]) -> String {
    categories
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn parse_enabled(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// The master switch, as the background cross-seed work sees it.
pub async fn enabled(state: &AppState) -> Result<bool, String> {
    if let Some(raw) = state.settings_overrides.get(ENABLED_KEY) {
        return Ok(parse_enabled(raw.expose()));
    }
    db::settings::get_bool(&state.db, ENABLED_KEY)
        .await
        .map(|value| value.unwrap_or(DEFAULT_ENABLED))
        .map_err(|error| error.to_string())
}

/// The configured cross-seed search categories. Empty means each target
/// indexer's own categories are used.
pub async fn categories(state: &AppState) -> Result<Vec<i32>, String> {
    if let Some(raw) = state.settings_overrides.get(CATEGORIES_KEY) {
        return Ok(parse_categories_text(raw.expose()));
    }
    let value = db::settings::get_string(&state.db, CATEGORIES_KEY)
        .await
        .map_err(|error| error.to_string())?;
    Ok(value
        .as_deref()
        .map(parse_categories_text)
        .unwrap_or_default())
}

/// The tag applied to torrents added as cross-seeds.
pub async fn tag(state: &AppState) -> Result<String, String> {
    if let Some(raw) = state.settings_overrides.get(TAG_KEY) {
        let value = raw.expose().trim();
        return Ok(if value.is_empty() {
            DEFAULT_TAG.to_owned()
        } else {
            value.to_owned()
        });
    }
    let value = db::settings::get_string(&state.db, TAG_KEY)
        .await
        .map_err(|error| error.to_string())?;
    Ok(value
        .map(|stored| stored.trim().to_owned())
        .filter(|stored| !stored.is_empty())
        .unwrap_or_else(|| DEFAULT_TAG.to_owned()))
}

async fn scan_interval_hours(state: &AppState) -> Result<i64, Problem> {
    crate::bounded_i64_setting_checked(
        state,
        SCAN_INTERVAL_KEY,
        MIN_SCAN_INTERVAL_HOURS,
        MAX_SCAN_INTERVAL_HOURS,
        DEFAULT_SCAN_INTERVAL_HOURS,
    )
    .await
}

/// One torrent-capable indexer that can be a cross-seed target.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedIndexer {
    id: i32,
    name: String,
    /// `torznab` or `cardigann`.
    kind: String,
    /// False when the indexer itself is disabled.
    enabled: bool,
    /// True when the indexer is a cross-seed target.
    selected: bool,
}

/// The cross-seed settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedSettings {
    /// Master switch. While off no searches or scans start, and existing
    /// torrents stay untouched.
    enabled: bool,
    /// Ids of the indexers selected as cross-seed targets.
    indexer_ids: Vec<i32>,
    /// Torrent-capable indexers, by name.
    indexers: Vec<CrossSeedIndexer>,
    /// Torznab or Newznab category ids cross-seed searches request. Empty
    /// uses each target indexer's categories.
    categories: Vec<i32>,
    /// Tag applied to torrents added as cross-seeds.
    tag: String,
    /// Hours between scheduled cross-seed scans.
    scan_interval_hours: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedSettingsPatch {
    enabled: Option<bool>,
    indexer_ids: Option<Vec<i32>>,
    categories: Option<Vec<i32>>,
    tag: Option<String>,
    scan_interval_hours: Option<i64>,
}

fn torrent_indexer_kind(kind: &str) -> bool {
    matches!(kind, indexer::TORZNAB | indexer::CARDIGANN)
}

fn indexer_views(indexers: &[db::indexers::Indexer]) -> Vec<CrossSeedIndexer> {
    indexers
        .iter()
        .filter(|indexer| torrent_indexer_kind(&indexer.model.kind))
        .map(|indexer| CrossSeedIndexer {
            id: indexer.model.id,
            name: indexer.model.name.clone(),
            kind: indexer.model.kind.clone(),
            enabled: indexer.model.enabled,
            selected: indexer.model.enable_cross_seed,
        })
        .collect()
}

async fn current(state: &AppState) -> Result<CrossSeedSettings, Problem> {
    let indexers = db::indexers::list(&state.db).await.map_err(failed)?;
    let indexers = indexer_views(&indexers);
    let indexer_ids = indexers
        .iter()
        .filter(|indexer| indexer.selected)
        .map(|indexer| indexer.id)
        .collect();
    let enabled = enabled(state).await.map_err(failed)?;
    let categories = categories(state).await.map_err(failed)?;
    let tag = tag(state).await.map_err(failed)?;
    let scan_interval_hours = scan_interval_hours(state).await?;
    Ok(CrossSeedSettings {
        enabled,
        indexer_ids,
        indexers,
        categories,
        tag,
        scan_interval_hours,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The cross-seed settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/cross-seed",
    operation_id = "get_cross_seed_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = CrossSeedSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsManage>,
    State(state): State<AppState>,
) -> Result<Json<CrossSeedSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the cross-seed settings. A changed interval wakes the running
/// scheduler so the next scan waits the new length. Turning the master switch
/// off or clearing the target indexers leaves existing torrents alone.
#[utoipa::path(
    put,
    path = "/api/v1/settings/cross-seed",
    operation_id = "update_cross_seed_settings",
    tag = "settings",
    request_body = CrossSeedSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = CrossSeedSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<CrossSeedSettingsPatch>,
) -> Result<Json<CrossSeedSettings>, Problem> {
    let sent = [
        body.enabled.is_some(),
        body.categories.is_some(),
        body.tag.is_some(),
        body.scan_interval_hours.is_some(),
    ];
    for ((_, key), sent) in FIELDS.iter().zip(sent) {
        if sent && state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
    }

    let indexer_ids = if let Some(ids) = &body.indexer_ids {
        let stored = db::indexers::list(&state.db).await.map_err(failed)?;
        let eligible: Vec<i32> = stored
            .iter()
            .filter(|indexer| torrent_indexer_kind(&indexer.model.kind))
            .map(|indexer| indexer.model.id)
            .collect();
        let mut selected = ids.clone();
        selected.sort_unstable();
        selected.dedup();
        if let Some(unknown) = selected.iter().find(|id| !eligible.contains(id)) {
            return Err(Problem::validation(
                "indexerIds",
                &format!("{unknown} is not a torrent-capable indexer"),
            ));
        }
        Some(selected)
    } else {
        None
    };

    let categories = if let Some(categories) = &body.categories {
        if categories.len() > MAX_CATEGORIES {
            return Err(Problem::validation(
                "categories",
                &format!("must have at most {MAX_CATEGORIES} entries"),
            ));
        }
        if categories
            .iter()
            .any(|id| !(0..=MAX_CATEGORY_ID).contains(id))
        {
            return Err(Problem::validation(
                "categories",
                &format!("must be between 0 and {MAX_CATEGORY_ID}"),
            ));
        }
        let mut unique: Vec<i32> = Vec::new();
        for id in categories {
            if !unique.contains(id) {
                unique.push(*id);
            }
        }
        Some(unique)
    } else {
        None
    };

    let tag = if let Some(tag) = &body.tag {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Err(Problem::validation("tag", "must not be empty"));
        }
        if trimmed.contains(',') {
            return Err(Problem::validation("tag", "must not contain commas"));
        }
        if trimmed.chars().count() > MAX_TAG_LEN {
            return Err(Problem::validation(
                "tag",
                &format!("must have at most {MAX_TAG_LEN} characters"),
            ));
        }
        Some(trimmed.to_owned())
    } else {
        None
    };

    if let Some(hours) = body.scan_interval_hours
        && !(MIN_SCAN_INTERVAL_HOURS..=MAX_SCAN_INTERVAL_HOURS).contains(&hours)
    {
        return Err(Problem::validation(
            "scanIntervalHours",
            &format!("must be between {MIN_SCAN_INTERVAL_HOURS} and {MAX_SCAN_INTERVAL_HOURS}"),
        ));
    }

    let before = current(&state).await?;
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let saved: Result<(), Problem> = async {
        if let Some(ids) = &indexer_ids {
            db::indexers::set_cross_seed_targets_in(&txn, ids)
                .await
                .map_err(failed)?;
        }
        if let Some(value) = body.enabled {
            set_bool(&txn, ENABLED_KEY, value).await.map_err(failed)?;
        }
        if let Some(categories) = &categories {
            set_string(&txn, CATEGORIES_KEY, &format_categories(categories))
                .await
                .map_err(failed)?;
        }
        if let Some(tag) = &tag {
            set_string(&txn, TAG_KEY, tag).await.map_err(failed)?;
        }
        if let Some(hours) = body.scan_interval_hours {
            set_i64(&txn, SCAN_INTERVAL_KEY, hours)
                .await
                .map_err(failed)?;
        }
        Ok(())
    }
    .await;
    match saved {
        Ok(()) => txn.commit().await.map_err(failed)?,
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback cross-seed settings update");
            }
            return Err(problem);
        }
    }
    if body.scan_interval_hours.is_some() {
        state.reschedule_tasks();
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field("enabled", before.enabled, after.enabled)
        .field("indexerIds", &before.indexer_ids, &after.indexer_ids)
        .field("categories", &before.categories, &after.categories)
        .field("tag", &before.tag, &after.tag)
        .field(
            "scanIntervalHours",
            before.scan_interval_hours,
            after.scan_interval_hours,
        );
    let event = Event::new("setting.updated")
        .target("setting", "cross-seed")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_override_parses_false_values_case_insensitively() {
        for raw in ["false", " FALSE ", "0", "no", "Off"] {
            assert!(!parse_enabled(raw), "{raw}");
        }
        for raw in ["true", " TRUE ", "1", "yes", "on", "anything"] {
            assert!(parse_enabled(raw), "{raw}");
        }
    }

    #[test]
    fn category_text_ignores_invalid_entries() {
        assert_eq!(
            parse_categories_text("2000, bogus 5000 -1 1000001 7030"),
            vec![2000, 5000, 7030]
        );
    }
}
