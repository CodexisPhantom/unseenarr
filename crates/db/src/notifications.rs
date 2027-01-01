//! Notification targets and their delivery queue (docs/04-database.md,
//! "Notification tables"). The URL arrives and leaves encrypted: this module
//! never sees plain text.

use std::fmt;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    ExprTrait, QueryFilter, QueryOrder, QuerySelect, Set, SqlErr, sea_query::Expr,
};

use crate::entities::{notification_deliveries, notification_targets};

/// The events a target can select.
pub const EVENTS: [&str; 9] = [
    "grabbed",
    "imported",
    "failed",
    "request_created",
    "request_approved",
    "request_denied",
    "request_fulfilled",
    "seeding_stopped",
    "seeding_disappeared",
];

#[derive(Debug)]
pub enum NotificationError {
    NotFound,
    NameTaken,
    Db(DbErr),
}

impl From<DbErr> for NotificationError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            _ => Self::Db(error),
        }
    }
}

/// What a caller sets on a target.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub kind: String,
    /// The encrypted URL, as `secret::encrypt` returns it.
    pub url: String,
    pub events: Vec<String>,
    pub enabled: bool,
}

// Manual `Debug`: the derived one would print the stored URL, which can
// carry a secret token (ADR 0011).
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &crate::secret::REDACTED)
            .field("events", &self.events)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Every target, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<notification_targets::Model>, DbErr> {
    notification_targets::Entity::find()
        .order_by_asc(notification_targets::Column::Name)
        .all(db)
        .await
}

pub async fn find(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<notification_targets::Model>, DbErr> {
    notification_targets::Entity::find_by_id(id).one(db).await
}

/// Refuses a plain-text URL at the write boundary (ADR 0011). The error
/// names only the field, never the value.
fn check_url(url: &str) -> Result<(), DbErr> {
    if crate::secret::is_ciphertext(url) {
        Ok(())
    } else {
        Err(DbErr::Custom(
            "notification target url is not encrypted".into(),
        ))
    }
}

pub async fn create(
    db: &DatabaseConnection,
    values: Values,
) -> Result<notification_targets::Model, NotificationError> {
    check_url(&values.url)?;
    Ok(notification_targets::ActiveModel {
        name: Set(values.name),
        kind: Set(values.kind),
        url: Set(values.url),
        events: Set(serde_json::json!(values.events)),
        enabled: Set(values.enabled),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Replaces every editable field in one transaction.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<notification_targets::Model, NotificationError> {
    let txn = crate::begin_immediate(db).await?;
    let updated = update_in(&txn, id, values).await?;
    txn.commit().await?;
    Ok(updated)
}

/// [`update`] on an existing transaction. The caller commits or rolls back.
pub async fn update_in(
    db: &impl ConnectionTrait,
    id: i32,
    values: Values,
) -> Result<notification_targets::Model, NotificationError> {
    check_url(&values.url)?;
    let mut target: notification_targets::ActiveModel = find(db, id)
        .await?
        .ok_or(NotificationError::NotFound)?
        .into();
    target.name = Set(values.name);
    target.kind = Set(values.kind);
    target.url = Set(values.url);
    target.events = Set(serde_json::json!(values.events));
    target.enabled = Set(values.enabled);
    Ok(target.update(db).await?)
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), NotificationError> {
    if notification_targets::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(NotificationError::NotFound);
    }
    Ok(())
}

/// Enabled targets that selected `event`.
pub async fn subscribed(
    db: &DatabaseConnection,
    event: &str,
) -> Result<Vec<notification_targets::Model>, DbErr> {
    Ok(notification_targets::Entity::find()
        .filter(notification_targets::Column::Enabled.eq(true))
        .order_by_asc(notification_targets::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .filter(|target| {
            target
                .events
                .as_array()
                .is_some_and(|events| events.iter().any(|e| e.as_str() == Some(event)))
        })
        .collect())
}

/// Queues a delivery, due now.
pub async fn enqueue(
    db: &DatabaseConnection,
    target_id: i32,
    event: &str,
    payload: &serde_json::Value,
) -> Result<(), DbErr> {
    let now = crate::now();
    notification_deliveries::ActiveModel {
        target_id: Set(target_id),
        event: Set(event.to_owned()),
        payload: Set(payload.clone()),
        attempts: Set(0),
        next_attempt_at: Set(now.clone()),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Deliveries whose `next_attempt_at` is at or before `now`, oldest first.
pub async fn due(
    db: &DatabaseConnection,
    now: &str,
    limit: u64,
) -> Result<Vec<notification_deliveries::Model>, DbErr> {
    notification_deliveries::Entity::find()
        .filter(notification_deliveries::Column::NextAttemptAt.lte(now))
        .order_by_asc(notification_deliveries::Column::NextAttemptAt)
        .order_by_asc(notification_deliveries::Column::Id)
        .limit(limit)
        .all(db)
        .await
}

pub async fn remove_delivery(db: &DatabaseConnection, id: i32) -> Result<(), DbErr> {
    notification_deliveries::Entity::delete_by_id(id)
        .exec(db)
        .await?;
    Ok(())
}

/// Increments the attempts and stores the error and the next time.
pub async fn retry(
    db: &DatabaseConnection,
    id: i32,
    error: &str,
    next_attempt_at: &str,
) -> Result<(), DbErr> {
    notification_deliveries::Entity::update_many()
        .col_expr(
            notification_deliveries::Column::Attempts,
            Expr::col(notification_deliveries::Column::Attempts).add(1),
        )
        .col_expr(
            notification_deliveries::Column::LastError,
            Expr::value(Some(error.to_owned())),
        )
        .col_expr(
            notification_deliveries::Column::NextAttemptAt,
            Expr::value(next_attempt_at.to_owned()),
        )
        .filter(notification_deliveries::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// `now + seconds`, in the format of [`crate::now`].
pub fn later(seconds: u64) -> String {
    (sea_orm::prelude::ChronoUtc::now() + std::time::Duration::from_secs(seconds))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            kind: "webhook".into(),
            url: "v1:needle-7890:y".into(),
            events: vec!["grabbed".into(), "failed".into()],
            enabled: true,
        }
    }

    #[test]
    fn later_uses_the_same_timestamp_format_as_now() {
        let (now, same, ahead) = (crate::now(), later(0), later(60));
        assert_eq!(same.len(), now.len());
        assert!(now.ends_with('Z') && same.ends_with('Z') && ahead.ends_with('Z'));
        assert!(ahead > crate::now());
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let beta = create(&db, values("Beta")).await.unwrap();
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(NotificationError::NameTaken)
        ));
        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);
        assert_eq!(find(&db, beta.id).await.unwrap().unwrap(), beta);
        assert_eq!(beta.events, json!(["grabbed", "failed"]));

        let mut changed = values("Beta");
        changed.events = vec!["imported".into()];
        changed.enabled = false;
        let updated = update(&db, beta.id, changed).await.unwrap();
        assert_eq!(updated.events, json!(["imported"]));
        assert!(!updated.enabled);
        assert!(matches!(
            update(&db, 999, values("x")).await,
            Err(NotificationError::NotFound)
        ));

        delete(&db, beta.id).await.unwrap();
        assert!(matches!(
            delete(&db, beta.id).await,
            Err(NotificationError::NotFound)
        ));
        assert!(find(&db, beta.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn plain_text_url_is_refused_and_debug_redacts_it() {
        let (db, _dir) = temp_db().await;

        let mut plain = values("Plain");
        plain.url = "https://hooks.example/hunter2-token".into();
        let plain_debug = format!("{plain:?}");
        assert!(!plain_debug.contains("hunter2-token"), "{plain_debug}");
        let refused = create(&db, plain).await.unwrap_err();
        assert!(
            !format!("{refused:?}").contains("hunter2-token"),
            "the error must not carry the value: {refused:?}"
        );
        assert!(
            list(&db).await.unwrap().is_empty(),
            "a refused create leaves nothing behind"
        );

        let created = create(&db, values("Encrypted")).await.unwrap();
        let model_debug = format!("{created:?}");
        assert!(!model_debug.contains("needle-7890"), "{model_debug}");
        assert!(
            model_debug.contains(crate::secret::REDACTED),
            "{model_debug}"
        );

        let mut plain_update = values("Encrypted");
        plain_update.url = "https://hooks.example/hunter2-token".into();
        assert!(update(&db, created.id, plain_update).await.is_err());
        assert_eq!(
            find(&db, created.id).await.unwrap().unwrap().url,
            "v1:needle-7890:y",
            "a refused update keeps the stored url"
        );
    }

    #[tokio::test]
    async fn subscribed_skips_disabled_and_unselected() {
        let (db, _dir) = temp_db().await;
        let on = create(&db, values("On")).await.unwrap();
        let mut off = values("Off");
        off.enabled = false;
        create(&db, off).await.unwrap();
        let mut other = values("Other");
        other.events = vec!["imported".into()];
        create(&db, other).await.unwrap();

        let ids = |targets: Vec<notification_targets::Model>| -> Vec<i32> {
            targets.into_iter().map(|t| t.id).collect()
        };
        assert_eq!(ids(subscribed(&db, "grabbed").await.unwrap()), [on.id]);
        assert_eq!(subscribed(&db, "imported").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn queue_orders_retries_and_removes() {
        let (db, _dir) = temp_db().await;
        let target = create(&db, values("Hook")).await.unwrap();
        enqueue(&db, target.id, "grabbed", &json!({"a": 1}))
            .await
            .unwrap();
        enqueue(&db, target.id, "failed", &json!({"b": 2}))
            .await
            .unwrap();

        let rows = due(&db, &crate::now(), 10).await.unwrap();
        let events: Vec<_> = rows.iter().map(|r| r.event.as_str()).collect();
        assert_eq!(events, ["grabbed", "failed"]);
        assert_eq!(due(&db, &crate::now(), 1).await.unwrap().len(), 1);

        retry(&db, rows[0].id, "HTTP 500", &later(3600))
            .await
            .unwrap();
        let rows_now = due(&db, &crate::now(), 10).await.unwrap();
        assert_eq!(rows_now.len(), 1, "a retried delivery waits");
        assert_eq!(rows_now[0].event, "failed");
        let all = notification_deliveries::Entity::find()
            .order_by_asc(notification_deliveries::Column::Id)
            .all(&db)
            .await
            .unwrap();
        assert_eq!(all[0].attempts, 1);
        assert_eq!(all[0].last_error.as_deref(), Some("HTTP 500"));

        remove_delivery(&db, rows[0].id).await.unwrap();
        remove_delivery(&db, rows[1].id).await.unwrap();
        assert!(due(&db, &later(7200), 10).await.unwrap().is_empty());

        enqueue(&db, target.id, "grabbed", &json!({}))
            .await
            .unwrap();
        delete(&db, target.id).await.unwrap();
        assert!(
            notification_deliveries::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty(),
            "deliveries go with their target"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_retries_count_every_attempt() {
        let (db, _dir) = temp_db().await;
        let target = create(&db, values("Hook")).await.unwrap();
        enqueue(&db, target.id, "grabbed", &json!({}))
            .await
            .unwrap();
        let id = due(&db, &crate::now(), 10).await.unwrap()[0].id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let first_db = db.clone();
        let second_db = db.clone();
        let first = tokio::spawn(async move { retry(&first_db, id, "first", &later(600)).await });
        let second =
            tokio::spawn(async move { retry(&second_db, id, "second", &later(600)).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hold.rollback().await.unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        let row = notification_deliveries::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.attempts, 2);
    }
}
