//! Retention for audit log, history, indexer history, AI chat, event and AI
//! rule run rows
//! (issue #372, issue #529, issue #674, docs/10-configuration.md,
//! docs/11-security.md).
//!
//! Every setting except AI chats defaults to 0, which keeps every row. The
//! AI chat setting defaults to 90 days. A value above zero is a number of
//! days: the daily prune tasks delete rows older than that.

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting for how long audit log rows are kept, in days. Zero keeps them all.
pub const AUDIT_RETENTION_KEY: &str = "audit_log.retention_days";
/// Setting for how long history rows are kept, in days. Zero keeps them all.
pub const HISTORY_RETENTION_KEY: &str = "history.retention_days";
/// Setting for how long indexer history rows are kept, in days. Zero keeps
/// them all.
pub const INDEXER_HISTORY_RETENTION_KEY: &str = "indexer_history.retention_days";
/// Setting for how long AI chat threads are kept, in days. Zero keeps them all.
pub const CHAT_RETENTION_KEY: &str = "ai.chat_retention_days";
/// Setting for how long events are kept, in days. Zero keeps them all.
pub const EVENTS_RETENTION_KEY: &str = "events.retention_days";
/// Setting for how long AI rule runs are kept, in days. Zero keeps them all.
pub const RULE_RUN_RETENTION_KEY: &str = "ai.rule_run_retention_days";
/// Default retention for audit log, history, events and rule runs, in days.
/// Zero means keep forever.
pub const DEFAULT_RETENTION_DAYS: i64 = 0;
/// Default retention for AI chat threads, in days.
pub const DEFAULT_CHAT_RETENTION_DAYS: i64 = 90;
/// The name of the audit log prune task.
pub const AUDIT_PRUNE_TASK: &str = "audit_log.prune";
/// The name of the history prune task.
pub const HISTORY_PRUNE_TASK: &str = "history.prune";
/// The name of the indexer history prune task.
pub const INDEXER_HISTORY_PRUNE_TASK: &str = "indexer_history.prune";
/// The name of the AI chat prune task.
pub const CHAT_PRUNE_TASK: &str = "ai.chats.prune";
/// The name of the event prune task.
pub const EVENTS_PRUNE_TASK: &str = "events.prune";
/// The name of the AI rule run prune task.
pub const RULE_RUN_PRUNE_TASK: &str = "ai.rule_runs.prune";

/// The retention settings for audit log, history, indexer history, AI chat,
/// event and AI rule run rows.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionSettings {
    /// Days audit log rows are kept. Zero keeps them all.
    audit_log_retention_days: i64,
    /// Days history rows are kept. Zero keeps them all.
    history_retention_days: i64,
    /// Days indexer history rows are kept. Zero keeps them all.
    indexer_history_retention_days: i64,
    /// Days AI chat threads are kept. Zero keeps them all.
    chat_retention_days: i64,
    /// Days events are kept. Zero keeps them all.
    events_retention_days: i64,
    /// Days finished AI rule runs are kept. Zero keeps them all.
    rule_run_retention_days: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPatch {
    audit_log_retention_days: Option<i64>,
    history_retention_days: Option<i64>,
    indexer_history_retention_days: Option<i64>,
    chat_retention_days: Option<i64>,
    events_retention_days: Option<i64>,
    rule_run_retention_days: Option<i64>,
}

const FIELDS: [(&str, &str); 6] = [
    ("auditLogRetentionDays", AUDIT_RETENTION_KEY),
    ("historyRetentionDays", HISTORY_RETENTION_KEY),
    ("indexerHistoryRetentionDays", INDEXER_HISTORY_RETENTION_KEY),
    ("chatRetentionDays", CHAT_RETENTION_KEY),
    ("eventsRetentionDays", EVENTS_RETENTION_KEY),
    ("ruleRunRetentionDays", RULE_RUN_RETENTION_KEY),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "retention settings");
    Problem::internal()
}

async fn days(state: &AppState, key: &str, default: i64) -> i64 {
    let value = if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse::<i64>().ok()
    } else {
        db::settings::get_i64(&state.db, key).await.ok().flatten()
    };
    value.filter(|days| *days >= 0).unwrap_or(default)
}

/// How long audit log rows are kept, in days. Zero keeps them all.
pub async fn audit_retention_days(state: &AppState) -> i64 {
    days(state, AUDIT_RETENTION_KEY, DEFAULT_RETENTION_DAYS).await
}

/// How long history rows are kept, in days. Zero keeps them all.
pub async fn history_retention_days(state: &AppState) -> i64 {
    days(state, HISTORY_RETENTION_KEY, DEFAULT_RETENTION_DAYS).await
}

/// How long indexer history rows are kept, in days. Zero keeps them all.
pub async fn indexer_history_retention_days(state: &AppState) -> i64 {
    days(state, INDEXER_HISTORY_RETENTION_KEY, DEFAULT_RETENTION_DAYS).await
}

/// How long AI chat threads are kept, in days. Zero keeps them all.
pub async fn chat_retention_days(state: &AppState) -> i64 {
    days(state, CHAT_RETENTION_KEY, DEFAULT_CHAT_RETENTION_DAYS).await
}

/// How long events are kept, in days. Zero keeps them all.
pub async fn events_retention_days(state: &AppState) -> i64 {
    days(state, EVENTS_RETENTION_KEY, DEFAULT_RETENTION_DAYS).await
}

/// How long finished AI rule runs are kept, in days. Zero keeps them all.
pub async fn rule_run_retention_days(state: &AppState) -> i64 {
    days(state, RULE_RUN_RETENTION_KEY, DEFAULT_RETENTION_DAYS).await
}

/// The cutoff for a retention window, in the stored timestamp format.
/// `None` when the window is zero: nothing is pruned. A window too large
/// to subtract from `now` also prunes nothing: every stored row is newer
/// than any cutoff that far back, and the unchecked subtraction would
/// panic instead.
fn cutoff(retention_days: i64, now: DateTime<Utc>) -> Option<String> {
    if retention_days <= 0 {
        return None;
    }
    let start = now.checked_sub_signed(TimeDelta::try_days(retention_days)?)?;
    Some(start.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// Deletes audit log rows older than `audit_log.retention_days` and
/// returns how many rows were removed. A zero setting deletes nothing.
pub async fn prune_audit(state: &AppState) -> Result<u64, String> {
    let retention_days = audit_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, Utc::now()) else {
        return Ok(0);
    };
    let removed = db::audit::prune_older_than(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned audit log rows");
    }
    Ok(removed)
}

/// Deletes history rows older than `history.retention_days` and returns
/// how many rows were removed. A zero setting deletes nothing.
pub async fn prune_history(state: &AppState) -> Result<u64, String> {
    let retention_days = history_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, Utc::now()) else {
        return Ok(0);
    };
    let removed = db::history::prune_older_than(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned history rows");
    }
    Ok(removed)
}

/// Deletes indexer history rows older than `indexer_history.retention_days`
/// and returns how many rows were removed. A zero setting deletes nothing.
pub async fn prune_indexer_history(state: &AppState) -> Result<u64, String> {
    let retention_days = indexer_history_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, Utc::now()) else {
        return Ok(0);
    };
    let removed = db::indexer_history::prune_older_than(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned indexer history rows");
    }
    Ok(removed)
}

/// Deletes events older than `events.retention_days` and returns how many
/// were removed. A zero setting deletes nothing. Events that a pending or
/// running run still points to stay. Finished runs keep their dedupe key and
/// have `event_id` set null.
pub async fn prune_events(state: &AppState) -> Result<u64, String> {
    let retention_days = events_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, Utc::now()) else {
        return Ok(0);
    };
    let removed = db::events::prune_older_than(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned events");
    }
    Ok(removed)
}

/// Deletes finished AI rule runs that finished before
/// `ai.rule_run_retention_days` and returns how many were removed. A zero
/// setting deletes nothing. A run without `finished_at` uses its `created_at`.
/// Pending and running runs are never removed.
pub async fn prune_rule_runs(state: &AppState) -> Result<u64, String> {
    let retention_days = rule_run_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, Utc::now()) else {
        return Ok(0);
    };
    let removed = db::ai_rules::prune_runs_older_than(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned AI rule runs");
    }
    Ok(removed)
}

/// Deletes AI chat threads whose `updated_at` is older than
/// `ai.chat_retention_days` and returns how many were removed. A zero setting
/// deletes no threads. Their messages and approvals cascade, open streams
/// close, and token usage rows older than the current UTC day are pruned.
pub async fn prune_chats(state: &AppState) -> Result<u64, String> {
    let now = Utc::now();
    let today = now.format("%Y-%m-%d").to_string();
    let usage_removed = db::ai_usage::prune_before_day(&state.db, &today)
        .await
        .map_err(|error| error.to_string())?;
    if usage_removed > 0 {
        tracing::info!(removed = usage_removed, "pruned AI token usage rows");
    }
    let retention_days = chat_retention_days(state).await;
    let Some(cutoff) = cutoff(retention_days, now) else {
        return Ok(0);
    };
    let removed_ids = db::ai_chat::prune_threads_updated_before(&state.db, &cutoff)
        .await
        .map_err(|error| error.to_string())?;
    for id in &removed_ids {
        state.ai_chat.close(*id);
    }
    let removed = removed_ids.len() as u64;
    if removed > 0 {
        tracing::info!(removed, retention_days, "pruned AI chat threads");
    }
    Ok(removed)
}

async fn current(state: &AppState) -> RetentionSettings {
    RetentionSettings {
        audit_log_retention_days: audit_retention_days(state).await,
        history_retention_days: history_retention_days(state).await,
        indexer_history_retention_days: indexer_history_retention_days(state).await,
        chat_retention_days: chat_retention_days(state).await,
        events_retention_days: events_retention_days(state).await,
        rule_run_retention_days: rule_run_retention_days(state).await,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    }
}

/// The retention settings for audit log rows, history rows, indexer history
/// rows, AI chats, events and AI rule runs.
#[utoipa::path(
    get,
    path = "/api/v1/settings/retention",
    operation_id = "get_retention_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = RetentionSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Json<RetentionSettings> {
    Json(current(&state).await)
}

/// Changes the retention settings for audit log rows, history rows, indexer
/// history rows, AI chats, events and AI rule runs, then prunes with the new
/// windows right away.
#[utoipa::path(
    put,
    path = "/api/v1/settings/retention",
    operation_id = "update_retention_settings",
    tag = "settings",
    request_body = RetentionPatch,
    responses(
        (status = 200, description = "The settings after the change", body = RetentionSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<RetentionPatch>,
) -> Result<Json<RetentionSettings>, Problem> {
    for ((field, key), value) in FIELDS.iter().zip([
        body.audit_log_retention_days,
        body.history_retention_days,
        body.indexer_history_retention_days,
        body.chat_retention_days,
        body.events_retention_days,
        body.rule_run_retention_days,
    ]) {
        let Some(value) = value else { continue };
        if state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
        if !(0..=3650).contains(&value) {
            return Err(Problem::validation(field, "must be between 0 and 3650"));
        }
    }

    let before = current(&state).await;
    if let Some(value) = body.audit_log_retention_days {
        db::settings::set_i64(&state.db, AUDIT_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.history_retention_days {
        db::settings::set_i64(&state.db, HISTORY_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.indexer_history_retention_days {
        db::settings::set_i64(&state.db, INDEXER_HISTORY_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.chat_retention_days {
        db::settings::set_i64(&state.db, CHAT_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.events_retention_days {
        db::settings::set_i64(&state.db, EVENTS_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.rule_run_retention_days {
        db::settings::set_i64(&state.db, RULE_RUN_RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    // Prune before recording the change, so the audit row for this change
    // is never a candidate for its own prune.
    if let Err(error) = prune_audit(&state).await {
        tracing::warn!(%error, "prune audit log rows after a settings change failed");
    }
    if let Err(error) = prune_history(&state).await {
        tracing::warn!(%error, "prune history rows after a settings change failed");
    }
    if let Err(error) = prune_indexer_history(&state).await {
        tracing::warn!(%error, "prune indexer history rows after a settings change failed");
    }
    if let Err(error) = prune_chats(&state).await {
        tracing::warn!(%error, "prune AI chat threads after a settings change failed");
    }
    if let Err(error) = prune_rule_runs(&state).await {
        tracing::warn!(%error, "prune AI rule runs after a settings change failed");
    }
    if let Err(error) = prune_events(&state).await {
        tracing::warn!(%error, "prune events after a settings change failed");
    }
    let after = current(&state).await;

    let changes = Changes::new()
        .field(
            "auditLogRetentionDays",
            before.audit_log_retention_days,
            after.audit_log_retention_days,
        )
        .field(
            "historyRetentionDays",
            before.history_retention_days,
            after.history_retention_days,
        )
        .field(
            "indexerHistoryRetentionDays",
            before.indexer_history_retention_days,
            after.indexer_history_retention_days,
        )
        .field(
            "chatRetentionDays",
            before.chat_retention_days,
            after.chat_retention_days,
        )
        .field(
            "eventsRetentionDays",
            before.events_retention_days,
            after.events_retention_days,
        )
        .field(
            "ruleRunRetentionDays",
            before.rule_run_retention_days,
            after.rule_run_retention_days,
        );
    let event = Event::new("setting.updated")
        .target("setting", "retention")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn zero_retention_has_no_cutoff_and_a_window_counts_back_days() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(cutoff(0, now), None);
        assert_eq!(cutoff(-1, now), None);
        assert_eq!(cutoff(i64::MAX, now), None);
        assert_eq!(cutoff(7, now).as_deref(), Some("2026-11-24T12:00:00.000Z"));
    }
}
