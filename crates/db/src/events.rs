//! Persisted domain events (ADR 0015, docs/04-database.md, "Events").

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, Statement,
};
use serde_json::Value;

use crate::entities::events;

/// Event kinds emitted by the app.
pub const KINDS: [&str; 8] = [
    "movie.added",
    "movie.requested",
    "release.grabbed",
    "download.completed",
    "download.failed",
    "import.completed",
    "import.failed",
    "search.empty",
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
/// (`crate::now`). Events a pending or running AI rule run still points at
/// stay so the run can read its trigger. Returns the number of rows deleted.
pub async fn prune_older_than(db: &DatabaseConnection, cutoff: &str) -> Result<u64, DbErr> {
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "DELETE FROM events WHERE created_at < ? AND NOT EXISTS (\
             SELECT 1 FROM ai_rule_runs WHERE ai_rule_runs.event_id = events.id \
             AND ai_rule_runs.status IN (?, ?))",
            [
                cutoff.into(),
                crate::ai_rules::STATUS_PENDING.into(),
                crate::ai_rules::STATUS_RUNNING.into(),
            ],
        ))
        .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::temp_db;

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
}
