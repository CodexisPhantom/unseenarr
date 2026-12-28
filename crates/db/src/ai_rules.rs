//! Event- and schedule-triggered AI rules and their persisted runs (ADR 0015,
//! docs/04-database.md, "AI rules"). A run is unique per rule and dedupe key.

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, SqlErr, Statement,
};
use serde_json::Value;

use crate::entities::{ai_rule_runs, ai_rules};

/// A run waiting for the worker.
pub const STATUS_PENDING: &str = "pending";
/// A run claimed by the worker.
pub const STATUS_RUNNING: &str = "running";
/// A run that completed.
pub const STATUS_OK: &str = "ok";
/// A run that failed before finishing the provider turn.
pub const STATUS_FAILED: &str = "failed";
/// A run that was not executed because of its rule's limits or lost access.
pub const STATUS_SKIPPED: &str = "skipped";

/// Why a pending run was skipped.
pub const SKIP_DEBOUNCED: &str = "debounced";
/// The rule's cooldown window was still open.
pub const SKIP_COOLDOWN: &str = "cooldown";
/// The hourly run cap was reached.
pub const SKIP_HOURLY_CAP: &str = "hourly_cap";
/// The rule's daily token cap was reached.
pub const SKIP_DAILY_TOKEN_CAP: &str = "daily_token_cap";
/// The global daily token cap was reached.
pub const SKIP_GLOBAL_TOKEN_CAP: &str = "global_token_cap";
/// The rule is disabled.
pub const SKIP_RULE_DISABLED: &str = "rule_disabled";
/// The rule's creator account is disabled.
pub const SKIP_CREATOR_DISABLED: &str = "creator_disabled";
/// The rule's creator lost a permission one of its tools needs.
pub const SKIP_PERMISSION_LOST: &str = "permission_lost";
/// The rule no longer exists (its cascade normally removes pending runs).
pub const SKIP_RULE_DELETED: &str = "rule_deleted";
/// Shutdown cancelled a run in flight.
pub const SKIP_CANCELLED: &str = "cancelled";
/// The creator must enrol a second factor under `auth.require_two_factor`.
pub const SKIP_TWO_FACTOR_REQUIRED: &str = "two_factor_required";
/// The rule's trigger changed after the run was queued.
pub const SKIP_TRIGGER_CHANGED: &str = "trigger_changed";

#[derive(Debug)]
pub enum RuleError {
    NotFound,
    NameTaken,
    Db(DbErr),
}

impl From<DbErr> for RuleError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            _ => Self::Db(error),
        }
    }
}

/// What a caller sets on a rule.
#[derive(Debug, Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub enabled: bool,
    pub event_kind: String,
    pub schedule: Option<String>,
    pub next_run_at: Option<String>,
    pub filters: Value,
    pub prompt_template: String,
    pub provider_id: Option<i32>,
    pub tools: Vec<String>,
    pub auto_approve: Vec<String>,
    pub debounce_seconds: i32,
    pub cooldown_seconds: i32,
    pub max_runs_per_hour: i32,
    pub max_tokens_per_day: i64,
}

/// Every rule, ordered by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<ai_rules::Model>, DbErr> {
    ai_rules::Entity::find()
        .order_by_asc(ai_rules::Column::Name)
        .all(db)
        .await
}

/// Enabled rules for one event kind, ordered by id.
pub async fn list_enabled_for_kind(
    db: &DatabaseConnection,
    kind: &str,
) -> Result<Vec<ai_rules::Model>, DbErr> {
    ai_rules::Entity::find()
        .filter(ai_rules::Column::Enabled.eq(true))
        .filter(ai_rules::Column::EventKind.eq(kind))
        .order_by_asc(ai_rules::Column::Id)
        .all(db)
        .await
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<ai_rules::Model>, DbErr> {
    ai_rules::Entity::find_by_id(id).one(db).await
}

pub async fn create(
    db: &DatabaseConnection,
    created_by: &str,
    values: Values,
) -> Result<ai_rules::Model, RuleError> {
    let now = crate::now();
    Ok(ai_rules::ActiveModel {
        name: Set(values.name),
        enabled: Set(values.enabled),
        event_kind: Set(values.event_kind),
        schedule: Set(values.schedule),
        next_run_at: Set(values.next_run_at),
        filters: Set(values.filters),
        prompt_template: Set(values.prompt_template),
        provider_id: Set(values.provider_id),
        tools: Set(tools_json(&values.tools)),
        auto_approve: Set(tools_json(&values.auto_approve)),
        debounce_seconds: Set(values.debounce_seconds),
        cooldown_seconds: Set(values.cooldown_seconds),
        max_runs_per_hour: Set(values.max_runs_per_hour),
        max_tokens_per_day: Set(values.max_tokens_per_day),
        created_by: Set(created_by.to_owned()),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Replaces every editable field of one rule.
pub async fn update(
    db: &impl ConnectionTrait,
    id: i32,
    values: Values,
) -> Result<ai_rules::Model, RuleError> {
    let Some(row) = find(db, id).await? else {
        return Err(RuleError::NotFound);
    };
    let mut active: ai_rules::ActiveModel = row.into();
    active.name = Set(values.name);
    active.enabled = Set(values.enabled);
    active.event_kind = Set(values.event_kind);
    active.schedule = Set(values.schedule);
    active.next_run_at = Set(values.next_run_at);
    active.filters = Set(values.filters);
    active.prompt_template = Set(values.prompt_template);
    active.provider_id = Set(values.provider_id);
    active.tools = Set(tools_json(&values.tools));
    active.auto_approve = Set(tools_json(&values.auto_approve));
    active.debounce_seconds = Set(values.debounce_seconds);
    active.cooldown_seconds = Set(values.cooldown_seconds);
    active.max_runs_per_hour = Set(values.max_runs_per_hour);
    active.max_tokens_per_day = Set(values.max_tokens_per_day);
    active.updated_at = Set(crate::now());
    Ok(active.update(db).await?)
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), RuleError> {
    if ai_rules::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(RuleError::NotFound);
    }
    Ok(())
}

fn tools_json(tools: &[String]) -> Value {
    Value::Array(tools.iter().cloned().map(Value::String).collect())
}

/// The configured tools of a rule, ignoring entries that are not strings.
#[must_use]
pub fn tools_of(rule: &ai_rules::Model) -> Vec<String> {
    string_list(&rule.tools)
}

/// The auto-approved tools of a rule, ignoring entries that are not strings.
#[must_use]
pub fn auto_approve_of(rule: &ai_rules::Model) -> Vec<String> {
    string_list(&rule.auto_approve)
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Every enabled scheduled rule whose next slot is at or before `now`,
/// ordered by id.
pub async fn list_due_schedules(
    db: &impl ConnectionTrait,
    now: &str,
) -> Result<Vec<ai_rules::Model>, DbErr> {
    ai_rules::Entity::find()
        .filter(ai_rules::Column::Enabled.eq(true))
        .filter(ai_rules::Column::EventKind.eq("schedule"))
        .filter(ai_rules::Column::NextRunAt.is_not_null())
        .filter(ai_rules::Column::NextRunAt.lte(now))
        .order_by_asc(ai_rules::Column::Id)
        .all(db)
        .await
}

/// Sets or clears a rule's next scheduled slot.
pub async fn set_next_run_at(
    db: &impl ConnectionTrait,
    id: i32,
    next_run_at: Option<&str>,
) -> Result<bool, DbErr> {
    let result = ai_rules::Entity::update_many()
        .col_expr(
            ai_rules::Column::NextRunAt,
            Expr::value(next_run_at.map(str::to_owned)),
        )
        .filter(ai_rules::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Stores a pending run unless one with the same rule and dedupe key exists.
pub async fn create_run(
    db: &impl ConnectionTrait,
    rule_id: i32,
    event_id: Option<i32>,
    dedupe_key: &str,
    due_at: &str,
) -> Result<Option<ai_rule_runs::Model>, DbErr> {
    let existing = ai_rule_runs::Entity::find()
        .filter(ai_rule_runs::Column::RuleId.eq(rule_id))
        .filter(ai_rule_runs::Column::DedupeKey.eq(dedupe_key))
        .one(db)
        .await?;
    if existing.is_some() {
        return Ok(None);
    }
    let inserted = ai_rule_runs::ActiveModel {
        rule_id: Set(rule_id),
        event_id: Set(event_id),
        dedupe_key: Set(dedupe_key.to_owned()),
        status: Set(STATUS_PENDING.to_owned()),
        due_at: Set(due_at.to_owned()),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await;
    match inserted {
        Ok(row) => Ok(Some(row)),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub async fn find_run(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<ai_rule_runs::Model>, DbErr> {
    ai_rule_runs::Entity::find_by_id(id).one(db).await
}

/// Stores the Assistant thread a run opened for approvals. Returns false when
/// the run already has one or does not exist.
pub async fn set_run_thread(
    db: &impl ConnectionTrait,
    id: i32,
    thread_id: i32,
) -> Result<bool, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::ThreadId, Expr::value(Some(thread_id)))
        .filter(ai_rule_runs::Column::Id.eq(id))
        .filter(ai_rule_runs::Column::ThreadId.is_null())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Every rule's runs, newest first, at most `limit`.
pub async fn list_runs_for_rule(
    db: &DatabaseConnection,
    rule_id: i32,
    limit: u64,
) -> Result<Vec<ai_rule_runs::Model>, DbErr> {
    ai_rule_runs::Entity::find()
        .filter(ai_rule_runs::Column::RuleId.eq(rule_id))
        .order_by_desc(ai_rule_runs::Column::Id)
        .limit(limit)
        .all(db)
        .await
}

/// Pending runs in creation order.
pub async fn list_pending_runs(db: &DatabaseConnection) -> Result<Vec<ai_rule_runs::Model>, DbErr> {
    ai_rule_runs::Entity::find()
        .filter(ai_rule_runs::Column::Status.eq(STATUS_PENDING))
        .order_by_asc(ai_rule_runs::Column::Id)
        .all(db)
        .await
}

/// Claims one pending run. Returns false when it was already handled.
pub async fn mark_running(
    db: &DatabaseConnection,
    id: i32,
    started_at: &str,
) -> Result<bool, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(STATUS_RUNNING))
        .col_expr(
            ai_rule_runs::Column::StartedAt,
            Expr::value(Some(started_at.to_owned())),
        )
        .filter(ai_rule_runs::Column::Id.eq(id))
        .filter(ai_rule_runs::Column::Status.eq(STATUS_PENDING))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Stores a terminal status and its safe output or error.
pub async fn mark_finished(
    db: &DatabaseConnection,
    id: i32,
    status: &str,
    output: Option<&str>,
    error: Option<&str>,
    reason: Option<&str>,
    finished_at: &str,
) -> Result<bool, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(status.to_owned()))
        .col_expr(
            ai_rule_runs::Column::Output,
            Expr::value(output.map(str::to_owned)),
        )
        .col_expr(
            ai_rule_runs::Column::Error,
            Expr::value(error.map(str::to_owned)),
        )
        .col_expr(
            ai_rule_runs::Column::Reason,
            Expr::value(reason.map(str::to_owned)),
        )
        .col_expr(
            ai_rule_runs::Column::FinishedAt,
            Expr::value(Some(finished_at.to_owned())),
        )
        .filter(ai_rule_runs::Column::Id.eq(id))
        .filter(ai_rule_runs::Column::Status.eq(STATUS_RUNNING))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Marks a pending run failed without claiming it. `started_at` stays null,
/// so a rule with an invalid configured tool does not count toward cooldown
/// or the hourly cap.
pub async fn mark_failed_pending(
    db: &DatabaseConnection,
    id: i32,
    error: &str,
    finished_at: &str,
) -> Result<bool, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(STATUS_FAILED))
        .col_expr(
            ai_rule_runs::Column::Error,
            Expr::value(Some(error.to_owned())),
        )
        .col_expr(
            ai_rule_runs::Column::FinishedAt,
            Expr::value(Some(finished_at.to_owned())),
        )
        .filter(ai_rule_runs::Column::Id.eq(id))
        .filter(ai_rule_runs::Column::Status.eq(STATUS_PENDING))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Marks a pending run skipped with `reason`.
pub async fn mark_skipped(
    db: &DatabaseConnection,
    id: i32,
    reason: &str,
    finished_at: &str,
) -> Result<bool, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(STATUS_SKIPPED))
        .col_expr(
            ai_rule_runs::Column::Reason,
            Expr::value(Some(reason.to_owned())),
        )
        .col_expr(
            ai_rule_runs::Column::FinishedAt,
            Expr::value(Some(finished_at.to_owned())),
        )
        .filter(ai_rule_runs::Column::Id.eq(id))
        .filter(ai_rule_runs::Column::Status.eq(STATUS_PENDING))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Whether a run of `rule_id` started strictly after `since`.
pub async fn has_started_after(
    db: &DatabaseConnection,
    rule_id: i32,
    since: &str,
) -> Result<bool, DbErr> {
    let count = ai_rule_runs::Entity::find()
        .filter(ai_rule_runs::Column::RuleId.eq(rule_id))
        .filter(ai_rule_runs::Column::StartedAt.gt(since))
        .count(db)
        .await?;
    Ok(count > 0)
}

/// How many runs of `rule_id` started at or after `since`.
pub async fn count_started_since(
    db: &DatabaseConnection,
    rule_id: i32,
    since: &str,
) -> Result<u64, DbErr> {
    ai_rule_runs::Entity::find()
        .filter(ai_rule_runs::Column::RuleId.eq(rule_id))
        .filter(ai_rule_runs::Column::StartedAt.gte(since))
        .count(db)
        .await
}

/// Marks runs still `running` at shutdown as skipped cancelled. Returns how
/// many rows changed.
pub async fn cancel_running_runs(db: &DatabaseConnection, now: &str) -> Result<u64, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(STATUS_SKIPPED))
        .col_expr(
            ai_rule_runs::Column::Reason,
            Expr::value(Some(SKIP_CANCELLED)),
        )
        .col_expr(
            ai_rule_runs::Column::FinishedAt,
            Expr::value(Some(now.to_owned())),
        )
        .filter(ai_rule_runs::Column::Status.eq(STATUS_RUNNING))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

/// Deletes finished runs whose finish time is before `cutoff`, in the stored
/// timestamp format (`crate::now`), in bounded batches. A run without
/// `finished_at` uses its `created_at`. Pending and running runs are never
/// removed. Returns the number of rows deleted.
pub async fn prune_runs_older_than(db: &DatabaseConnection, cutoff: &str) -> Result<u64, DbErr> {
    const PRUNE_BATCH: i64 = 500;
    let mut removed = 0u64;
    loop {
        let result = db
            .execute_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM ai_rule_runs WHERE id IN (\
                    SELECT id FROM ai_rule_runs \
                    WHERE status IN ('ok', 'failed', 'skipped') \
                      AND COALESCE(finished_at, created_at) < ? \
                    ORDER BY id LIMIT ?\
                )",
                [cutoff.to_owned().into(), PRUNE_BATCH.into()],
            ))
            .await?;
        let batch = result.rows_affected();
        removed += batch;
        if batch < PRUNE_BATCH.unsigned_abs() {
            break;
        }
    }
    Ok(removed)
}

/// Marks runs a killed process left at `running` as failed. Returns how
/// many rows changed.
pub async fn recover_stale_runs(db: &DatabaseConnection, now: &str) -> Result<u64, DbErr> {
    let result = ai_rule_runs::Entity::update_many()
        .col_expr(ai_rule_runs::Column::Status, Expr::value(STATUS_FAILED))
        .col_expr(
            ai_rule_runs::Column::Error,
            Expr::value(Some("Interrupted by a restart.".to_owned())),
        )
        .col_expr(
            ai_rule_runs::Column::FinishedAt,
            Expr::value(Some(now.to_owned())),
        )
        .filter(ai_rule_runs::Column::Status.eq(STATUS_RUNNING))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{insert_user, temp_db};

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            enabled: true,
            event_kind: "release.grabbed".into(),
            schedule: None,
            next_run_at: None,
            filters: json!({ "movieId": 7 }),
            prompt_template: "Release {{title}} was grabbed".into(),
            provider_id: None,
            tools: vec!["list_movies".into()],
            auto_approve: vec![],
            debounce_seconds: 5,
            cooldown_seconds: 60,
            max_runs_per_hour: 10,
            max_tokens_per_day: 1000,
        }
    }

    #[tokio::test]
    async fn rules_crud_and_name_uniqueness() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let alpha = create(&db, "u1", values("Alpha")).await.unwrap();
        assert_eq!(alpha.created_by, "u1");
        assert_eq!(tools_of(&alpha), vec!["list_movies"]);
        assert_eq!(alpha.debounce_seconds, 5);
        assert!(matches!(
            create(&db, "u1", values("Alpha")).await,
            Err(RuleError::NameTaken)
        ));
        create(&db, "u1", values("Beta")).await.unwrap();
        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|rule| rule.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Alpha");
        changed.enabled = false;
        changed.event_kind = "import.failed".into();
        changed.auto_approve = vec!["grab_release".into()];
        let updated = update(&db, alpha.id, changed).await.unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.event_kind, "import.failed");
        assert_eq!(auto_approve_of(&updated), vec!["grab_release"]);
        assert!(
            list_enabled_for_kind(&db, "import.failed")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            list_enabled_for_kind(&db, "release.grabbed")
                .await
                .unwrap()
                .iter()
                .map(|rule| rule.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Beta"]
        );
        assert!(matches!(
            update(&db, 999, values("Missing")).await,
            Err(RuleError::NotFound)
        ));
        delete(&db, alpha.id).await.unwrap();
        assert!(matches!(
            delete(&db, alpha.id).await,
            Err(RuleError::NotFound)
        ));
    }

    #[tokio::test]
    async fn runs_dedupe_on_rule_and_key_and_track_limits() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let rule = create(&db, "u1", values("Alpha")).await.unwrap();
        let first = create_run(&db, rule.id, None, "download:1", "2026-12-20T00:00:00.000Z")
            .await
            .unwrap()
            .expect("first run inserted");
        assert_eq!(first.status, STATUS_PENDING);
        assert!(
            create_run(&db, rule.id, None, "download:1", "2026-12-20T00:00:00.000Z")
                .await
                .unwrap()
                .is_none()
        );
        let second = create_run(&db, rule.id, None, "download:2", "2026-12-20T00:00:00.000Z")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(list_pending_runs(&db).await.unwrap().len(), 2);
        assert!(
            mark_running(&db, first.id, "2026-12-20T00:00:01.000Z")
                .await
                .unwrap()
        );
        assert!(
            !mark_running(&db, first.id, "2026-12-20T00:00:01.000Z")
                .await
                .unwrap()
        );
        assert!(
            mark_finished(
                &db,
                first.id,
                STATUS_OK,
                Some("done"),
                None,
                None,
                "2026-12-20T00:00:02.000Z",
            )
            .await
            .unwrap()
        );
        assert!(
            has_started_after(&db, rule.id, "2026-12-20T00:00:00.000Z")
                .await
                .unwrap()
        );
        assert_eq!(
            count_started_since(&db, rule.id, "2026-12-20T00:00:00.000Z")
                .await
                .unwrap(),
            1
        );
        assert!(
            mark_skipped(&db, second.id, SKIP_COOLDOWN, "2026-12-20T00:00:03.000Z",)
                .await
                .unwrap()
        );
        let stored = find_run(&db, second.id).await.unwrap().unwrap();
        assert_eq!(stored.status, STATUS_SKIPPED);
        assert_eq!(stored.reason.as_deref(), Some(SKIP_COOLDOWN));
        assert_eq!(list_runs_for_rule(&db, rule.id, 10).await.unwrap().len(), 2);
        assert!(list_runs_for_rule(&db, rule.id, 1).await.unwrap().len() == 1);

        // A run left running by a crash is recovered on startup.
        let third = create_run(&db, rule.id, None, "download:3", "2026-12-20T00:00:00.000Z")
            .await
            .unwrap()
            .unwrap();
        mark_running(&db, third.id, "2026-12-20T00:00:04.000Z")
            .await
            .unwrap();
        assert_eq!(
            recover_stale_runs(&db, "2026-12-20T00:00:05.000Z")
                .await
                .unwrap(),
            1
        );
        let recovered = find_run(&db, third.id).await.unwrap().unwrap();
        assert_eq!(recovered.status, STATUS_FAILED);
        assert!(recovered.error.unwrap().contains("restart"));
    }

    #[tokio::test]
    async fn scheduled_rules_store_schedule_next_run_and_run_thread() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let mut scheduled = values("Nightly");
        scheduled.event_kind = "schedule".into();
        scheduled.schedule = Some("0 3 * * *".into());
        scheduled.next_run_at = Some("2026-12-21T03:00:00.000Z".into());
        scheduled.filters = json!({});
        scheduled.debounce_seconds = 0;
        let rule = create(&db, "u1", scheduled.clone()).await.unwrap();
        assert_eq!(rule.schedule.as_deref(), Some("0 3 * * *"));
        assert_eq!(
            rule.next_run_at.as_deref(),
            Some("2026-12-21T03:00:00.000Z")
        );
        assert_eq!(
            list_due_schedules(&db, "2026-12-21T02:59:59.999Z")
                .await
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            list_due_schedules(&db, "2026-12-21T03:00:00.000Z")
                .await
                .unwrap()
                .iter()
                .map(|rule| rule.id)
                .collect::<Vec<_>>(),
            vec![rule.id]
        );
        assert!(
            set_next_run_at(&db, rule.id, Some("2026-12-22T03:00:00.000Z"))
                .await
                .unwrap()
        );
        let advanced = find(&db, rule.id).await.unwrap().unwrap();
        assert_eq!(
            advanced.next_run_at.as_deref(),
            Some("2026-12-22T03:00:00.000Z")
        );
        let mut disabled = scheduled.clone();
        disabled.name = "Disabled".into();
        disabled.enabled = false;
        disabled.next_run_at = None;
        let disabled = create(&db, "u1", disabled).await.unwrap();
        assert_eq!(disabled.next_run_at, None);
        assert_eq!(
            list_due_schedules(&db, "2026-12-30T00:00:00.000Z")
                .await
                .unwrap()
                .iter()
                .map(|rule| rule.id)
                .collect::<Vec<_>>(),
            vec![rule.id]
        );

        let run = create_run(
            &db,
            rule.id,
            None,
            "schedule:slot",
            "2026-12-21T03:00:00.000Z",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(run.thread_id, None);
        let thread = crate::ai_chat::create_thread(&db, "u1", "Nightly", None)
            .await
            .unwrap();
        let other = crate::ai_chat::create_thread(&db, "u1", "Other", None)
            .await
            .unwrap();
        assert!(set_run_thread(&db, run.id, thread.id).await.unwrap());
        assert!(!set_run_thread(&db, run.id, other.id).await.unwrap());
        assert_eq!(
            find_run(&db, run.id).await.unwrap().unwrap().thread_id,
            Some(thread.id)
        );
    }

    #[tokio::test]
    async fn prune_uses_finish_time_and_keeps_pending_and_running_runs() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let rule = create(&db, "u1", values("Prune")).await.unwrap();
        let cutoff = "2026-12-01T00:00:00.000Z";
        let old = "2026-11-30T23:59:59.999Z";
        let fresh = "2026-12-01T00:00:00.001Z";
        let insert = |key: &str, status: &str, created_at: String, finished_at: Option<String>| {
            let db = db.clone();
            let key = key.to_owned();
            let status = status.to_owned();
            async move {
                ai_rule_runs::ActiveModel {
                    rule_id: Set(rule.id),
                    dedupe_key: Set(key),
                    status: Set(status),
                    due_at: Set(created_at.clone()),
                    finished_at: Set(finished_at),
                    created_at: Set(created_at),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .unwrap()
                .id
            }
        };
        let fresh_finish = insert(
            "fresh-finish",
            STATUS_OK,
            old.to_owned(),
            Some(fresh.to_owned()),
        )
        .await;
        let old_finish = insert(
            "old-finish",
            STATUS_FAILED,
            fresh.to_owned(),
            Some(old.to_owned()),
        )
        .await;
        let at_cutoff = insert(
            "at-cutoff",
            STATUS_OK,
            old.to_owned(),
            Some(cutoff.to_owned()),
        )
        .await;
        let before_cutoff = insert(
            "before-cutoff",
            STATUS_SKIPPED,
            old.to_owned(),
            Some(old.to_owned()),
        )
        .await;
        let no_finish = insert("no-finish", STATUS_OK, old.to_owned(), None).await;
        let pending = insert("pending", STATUS_PENDING, old.to_owned(), None).await;
        let running = insert("running", STATUS_RUNNING, old.to_owned(), None).await;

        assert_eq!(prune_runs_older_than(&db, cutoff).await.unwrap(), 3);
        for kept in [fresh_finish, at_cutoff, pending, running] {
            assert!(
                find_run(&db, kept).await.unwrap().is_some(),
                "missing {kept}"
            );
        }
        for removed in [old_finish, before_cutoff, no_finish] {
            assert!(
                find_run(&db, removed).await.unwrap().is_none(),
                "kept {removed}"
            );
        }
    }
}
