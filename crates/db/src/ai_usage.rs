//! Daily AI token usage (ADR 0015, docs/04-database.md, "AI token usage").
//! Every provider call records its token count with the UTC day, the rule id
//! when a rule made the call and the chat thread id when chat made it.

use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbErr, Set, Statement};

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
    let now = crate::now();
    ai_token_usage::ActiveModel {
        day: Set(day_of(&now).to_owned()),
        rule_id: Set(rule_id),
        thread_id: Set(thread_id),
        tokens: Set(i64::try_from(tokens).unwrap_or(i64::MAX)),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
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
}
