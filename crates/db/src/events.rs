//! Persisted domain events (ADR 0015, docs/04-database.md, "Events").

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, Statement,
};
use serde_json::Value;

use crate::entities::events;

/// Event kinds emitted by the app.
pub const KINDS: [&str; 14] = [
    "movie.added",
    "movie.requested",
    "release.grabbed",
    "download.completed",
    "download.failed",
    "import.completed",
    "import.failed",
    "search.empty",
    "show.added",
    "show.requested",
    "request.approved",
    "request.denied",
    "subtitle.downloaded",
    "task.failed",
];

/// Result of storing one event: the persisted row and whether it is new.
#[derive(Debug)]
pub struct Emitted {
    pub event: events::Model,
    pub inserted: bool,
}

/// Stores an event. A row with the same kind and dedupe key already stored
/// is returned instead of inserting a second one.
pub async fn emit(
    db: &DatabaseConnection,
    kind: &str,
    payload: Value,
    actor: &str,
    dedupe_key: Option<&str>,
) -> Result<events::Model, DbErr> {
    Ok(emit_new(db, kind, payload, actor, dedupe_key).await?.event)
}

/// Like [`emit`], and reports whether this call inserted the row.
pub async fn emit_new(
    db: &DatabaseConnection,
    kind: &str,
    payload: Value,
    actor: &str,
    dedupe_key: Option<&str>,
) -> Result<Emitted, DbErr> {
    if !KINDS.contains(&kind) {
        return Err(DbErr::Custom(format!("unknown event kind `{kind}`")));
    }
    if let Some(key) = dedupe_key
        && let Some(existing) = find_by_dedupe(db, kind, key).await?
    {
        return Ok(Emitted {
            event: existing,
            inserted: false,
        });
    }
    let inserted = events::ActiveModel {
        kind: Set(kind.to_owned()),
        payload: Set(payload),
        actor: Set(actor.to_owned()),
        dedupe_key: Set(dedupe_key.map(str::to_owned)),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await;
    match inserted {
        Ok(event) => Ok(Emitted {
            event,
            inserted: true,
        }),
        Err(error) => {
            if let Some(key) = dedupe_key
                && matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_)))
                && let Some(existing) = find_by_dedupe(db, kind, key).await?
            {
                return Ok(Emitted {
                    event: existing,
                    inserted: false,
                });
            }
            Err(error)
        }
    }
}

async fn find_by_dedupe(
    db: &DatabaseConnection,
    kind: &str,
    dedupe_key: &str,
) -> Result<Option<events::Model>, DbErr> {
    events::Entity::find()
        .filter(events::Column::Kind.eq(kind))
        .filter(events::Column::DedupeKey.eq(dedupe_key))
        .one(db)
        .await
}

/// One event by id.
pub async fn find(
    db: &impl sea_orm::ConnectionTrait,
    id: i32,
) -> Result<Option<events::Model>, DbErr> {
    events::Entity::find_by_id(id).one(db).await
}

/// Every event in insertion order.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<events::Model>, DbErr> {
    events::Entity::find()
        .order_by_asc(events::Column::Id)
        .all(db)
        .await
}

/// Deletes events created before `cutoff`, in the stored timestamp format
/// (`crate::now`), in bounded batches. Events that a pending or running AI rule
/// run still points to are skipped. Finished runs keep their dedupe key and
/// have `event_id` set null. Returns the number of rows deleted.
pub async fn prune_older_than(db: &DatabaseConnection, cutoff: &str) -> Result<u64, DbErr> {
    const PRUNE_BATCH: i64 = 500;
    let mut removed = 0u64;
    loop {
        let result = db
            .execute_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM events WHERE id IN (\
                    SELECT e.id FROM events e \
                    WHERE e.created_at < ? \
                      AND NOT EXISTS (\
                          SELECT 1 FROM ai_rule_runs r \
                          WHERE r.event_id = e.id \
                            AND r.status IN ('pending', 'running') \
                      ) \
                    ORDER BY e.id LIMIT ?\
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{insert_user, temp_db};

    async fn event_at(db: &DatabaseConnection, dedupe_key: &str, created_at: &str) -> i32 {
        events::ActiveModel {
            kind: Set("movie.added".to_owned()),
            payload: Set(json!({ "movieId": 1 })),
            actor: Set("system".to_owned()),
            dedupe_key: Set(Some(dedupe_key.to_owned())),
            created_at: Set(created_at.to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn run_at(
        db: &DatabaseConnection,
        rule_id: i32,
        event_id: Option<i32>,
        dedupe_key: &str,
        status: &str,
        finished_at: Option<&str>,
        created_at: &str,
    ) -> i32 {
        crate::entities::ai_rule_runs::ActiveModel {
            rule_id: Set(rule_id),
            event_id: Set(event_id),
            dedupe_key: Set(dedupe_key.to_owned()),
            status: Set(status.to_owned()),
            due_at: Set(created_at.to_owned()),
            finished_at: Set(finished_at.map(str::to_owned)),
            created_at: Set(created_at.to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn stores_kind_payload_actor_and_dedupe_key_once() {
        let (db, _dir) = temp_db().await;
        let first = emit(
            &db,
            "release.grabbed",
            json!({ "downloadId": 7, "releaseTitle": "Dune.2021.1080p" }),
            "u1",
            Some("download:7"),
        )
        .await
        .unwrap();
        assert_eq!(first.kind, "release.grabbed");
        assert_eq!(
            first.payload,
            json!({ "downloadId": 7, "releaseTitle": "Dune.2021.1080p" })
        );
        assert_eq!(first.actor, "u1");
        assert_eq!(first.dedupe_key.as_deref(), Some("download:7"));

        let again = emit_new(
            &db,
            "release.grabbed",
            json!({ "downloadId": 7 }),
            "u1",
            Some("download:7"),
        )
        .await
        .unwrap();
        assert!(!again.inserted);
        assert_eq!(again.event.id, first.id);

        let other_kind = emit(
            &db,
            "import.completed",
            json!({ "downloadId": 7 }),
            "system",
            Some("download:7"),
        )
        .await
        .unwrap();
        assert_ne!(other_kind.id, first.id);

        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[tokio::test]
    async fn events_without_a_key_are_not_deduped_and_kinds_are_checked() {
        let (db, _dir) = temp_db().await;
        let first = emit(&db, "search.empty", json!({ "movieId": 1 }), "system", None)
            .await
            .unwrap();
        let second = emit(&db, "search.empty", json!({ "movieId": 1 }), "system", None)
            .await
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(list(&db).await.unwrap().len(), 2);

        assert!(
            emit(&db, "movie.exploded", json!({}), "u1", None)
                .await
                .is_err()
        );
        assert_eq!(list(&db).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn agent_actors_are_stored_as_given() {
        let (db, _dir) = temp_db().await;
        let stored = emit(
            &db,
            "movie.requested",
            json!({ "title": "Dune" }),
            "agent:assistant",
            Some("request:1"),
        )
        .await
        .unwrap();
        assert_eq!(stored.actor, "agent:assistant");
    }

    #[tokio::test]
    async fn prune_skips_active_runs_and_keeps_the_cutoff_boundary() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let rule = crate::ai_rules::create(
            &db,
            "u1",
            crate::ai_rules::Values {
                name: "Prune rule".into(),
                enabled: true,
                event_kind: "movie.added".into(),
                schedule: None,
                next_run_at: None,
                filters: json!({}),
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
        let cutoff = "2026-12-01T00:00:00.000Z";
        let before = event_at(&db, "before", "2026-11-30T23:59:59.999Z").await;
        let at = event_at(&db, "at", cutoff).await;
        let pending = event_at(&db, "pending", "2026-11-30T23:59:59.999Z").await;
        let running = event_at(&db, "running", "2026-11-30T23:59:59.999Z").await;
        let finished = event_at(&db, "finished", "2026-11-30T23:59:59.999Z").await;
        run_at(&db, rule.id, Some(pending), "p", "pending", None, cutoff).await;
        run_at(&db, rule.id, Some(running), "r", "running", None, cutoff).await;
        let finished_run = run_at(
            &db,
            rule.id,
            Some(finished),
            "f",
            "ok",
            Some("2026-11-30T23:59:59.999Z"),
            cutoff,
        )
        .await;

        assert_eq!(prune_older_than(&db, cutoff).await.unwrap(), 2);
        assert!(find(&db, before).await.unwrap().is_none());
        assert!(find(&db, finished).await.unwrap().is_none());
        for kept in [at, pending, running] {
            assert!(find(&db, kept).await.unwrap().is_some(), "missing {kept}");
        }
        let run = crate::ai_rules::find_run(&db, finished_run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.event_id, None);
    }
}
