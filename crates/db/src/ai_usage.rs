//! Daily AI token usage (ADR 0015, docs/04-database.md, "AI token usage").
//! Every provider call records its token count with the UTC day, the rule id
//! when a rule made the call and the chat thread id when chat made it.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, Set, SqlErr, Statement,
};

use crate::entities::ai_token_usage;

/// The UTC day part of a stored timestamp, `YYYY-MM-DD`.
#[must_use]
pub fn day_of(timestamp: &str) -> &str {
    timestamp.get(..10).unwrap_or(timestamp)
}

/// Records the tokens of one provider call on the current UTC day.
pub async fn record(
    db: &DatabaseConnection,
    rule_id: Option<i32>,
    thread_id: Option<i32>,
    tokens: u64,
) -> Result<(), DbErr> {
    let day = day_of(&crate::now()).to_owned();
    record_on(db, rule_id, thread_id, &day, tokens).await
}

/// Records the tokens of one provider call on `day` (`YYYY-MM-DD`).
pub async fn record_on(
    db: &DatabaseConnection,
    rule_id: Option<i32>,
    thread_id: Option<i32>,
    day: &str,
    tokens: u64,
) -> Result<(), DbErr> {
    ai_token_usage::ActiveModel {
        day: Set(day.to_owned()),
        rule_id: Set(rule_id),
        thread_id: Set(thread_id),
        tokens: Set(i64::try_from(tokens).unwrap_or(i64::MAX)),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Records tokens attributed to a rule or chat thread. When the rule or
/// thread no longer exists, the foreign key violation retries without the id
/// so the global total stays accurate. Any other database error is returned.
pub async fn record_attributed(
    db: &DatabaseConnection,
    rule_id: Option<i32>,
    thread_id: Option<i32>,
    day: &str,
    tokens: u64,
) -> Result<(), DbErr> {
    match record_on(db, rule_id, thread_id, day, tokens).await {
        Ok(()) => Ok(()),
        Err(error)
            if (rule_id.is_some() || thread_id.is_some())
                && matches!(
                    error.sql_err(),
                    Some(SqlErr::ForeignKeyConstraintViolation(_))
                ) =>
        {
            record_on(db, None, None, day, tokens).await
        }
        Err(error) => Err(error),
    }
}

/// Deletes usage rows from days before `day` and returns how many were
/// removed.
pub async fn prune_before_day(db: &DatabaseConnection, day: &str) -> Result<u64, DbErr> {
    let result = ai_token_usage::Entity::delete_many()
        .filter(ai_token_usage::Column::Day.lt(day))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

/// Tokens spent on `day`, across rules and chat.
pub async fn total_for_day(db: &impl ConnectionTrait, day: &str) -> Result<u64, DbErr> {
    sum(
        db,
        "SELECT COALESCE(SUM(tokens), 0) AS total FROM ai_token_usage WHERE day = ?",
        [day.into()],
    )
    .await
}

/// Tokens spent by one rule on `day`.
pub async fn total_for_rule_day(
    db: &impl ConnectionTrait,
    rule_id: i32,
    day: &str,
) -> Result<u64, DbErr> {
    sum(
        db,
        "SELECT COALESCE(SUM(tokens), 0) AS total FROM ai_token_usage WHERE day = ? AND rule_id = ?",
        [day.into(), rule_id.into()],
    )
    .await
}

async fn sum(
    db: &impl ConnectionTrait,
    sql: &str,
    values: impl IntoIterator<Item = sea_orm::Value>,
) -> Result<u64, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            sql,
            values,
        ))
        .await?;
    let total: i64 = row
        .map(|row| row.try_get("", "total"))
        .transpose()?
        .unwrap_or(0);
    Ok(u64::try_from(total.max(0)).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{insert_user, temp_db};

    #[tokio::test]
    async fn records_global_and_rule_totals_for_one_day() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let rule = crate::ai_rules::create(
            &db,
            "u1",
            crate::ai_rules::Values {
                name: "Alpha".into(),
                enabled: true,
                event_kind: "movie.added".into(),
                schedule: None,
                next_run_at: None,
                filters: serde_json::json!({}),
                prompt_template: "Added".into(),
                provider_id: None,
                tools: vec![],
                auto_approve: vec![],
                debounce_seconds: 0,
                cooldown_seconds: 0,
                max_runs_per_hour: 10,
                max_tokens_per_day: 1000,
            },
        )
        .await
        .unwrap();
        record(&db, Some(rule.id), None, 120).await.unwrap();
        record(&db, Some(rule.id), None, 80).await.unwrap();
        record(&db, None, None, 50).await.unwrap();
        let today = crate::now();
        let day = day_of(&today);
        assert_eq!(total_for_rule_day(&db, rule.id, day).await.unwrap(), 200);
        assert_eq!(total_for_day(&db, day).await.unwrap(), 250);
        assert_eq!(total_for_day(&db, "1999-01-01").await.unwrap(), 0);
        assert_eq!(day_of("2026-12-20T01:02:03.456Z"), "2026-12-20");
        assert_eq!(day_of("2026-12-20"), "2026-12-20");
    }

    #[tokio::test]
    async fn record_on_keeps_the_given_day_and_prune_removes_older_days() {
        let (db, _dir) = temp_db().await;
        record_on(&db, None, None, "2026-12-19", 10).await.unwrap();
        record_on(&db, None, None, "2026-12-20", 20).await.unwrap();
        assert_eq!(total_for_day(&db, "2026-12-19").await.unwrap(), 10);
        assert_eq!(total_for_day(&db, "2026-12-20").await.unwrap(), 20);
        assert_eq!(prune_before_day(&db, "2026-12-20").await.unwrap(), 1);
        assert_eq!(total_for_day(&db, "2026-12-19").await.unwrap(), 0);
        assert_eq!(total_for_day(&db, "2026-12-20").await.unwrap(), 20);
    }

    #[tokio::test]
    async fn record_attributed_retries_only_a_foreign_key_violation() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let rule = crate::ai_rules::create(
            &db,
            "u1",
            crate::ai_rules::Values {
                name: "Alpha".into(),
                enabled: true,
                event_kind: "movie.added".into(),
                schedule: None,
                next_run_at: None,
                filters: serde_json::json!({}),
                prompt_template: "Added".into(),
                provider_id: None,
                tools: vec![],
                auto_approve: vec![],
                debounce_seconds: 0,
                cooldown_seconds: 0,
                max_runs_per_hour: 10,
                max_tokens_per_day: 1000,
            },
        )
        .await
        .unwrap();
        let day = "2026-12-20";

        // A missing rule retries without the rule id so the global total stays.
        record_attributed(&db, Some(9999), None, day, 10)
            .await
            .unwrap();
        let rows = ai_token_usage::Entity::find().all(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rule_id, None);
        assert_eq!(rows[0].tokens, 10);

        // Any other error propagates instead of retrying without the id.
        db.execute_unprepared(
            "CREATE TRIGGER fail_rule_usage BEFORE INSERT ON ai_token_usage \
             WHEN NEW.rule_id IS NOT NULL BEGIN SELECT RAISE(FAIL, 'boom'); END",
        )
        .await
        .unwrap();
        let error = record_attributed(&db, Some(rule.id), None, day, 20)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("boom"), "{error}");
        assert_eq!(total_for_day(&db, day).await.unwrap(), 10);
    }
}
