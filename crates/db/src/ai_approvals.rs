//! Approvals for mutating AI tool calls (ADR 0015, docs/04-database.md,
//! "AI approvals"). A pending call stores the exact model arguments and
//! expires after 24 hours. Only one decision can claim a pending row.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set,
};
use serde_json::Value;

use crate::entities::ai_approvals;

/// Status of a call waiting for a person.
pub const STATUS_PENDING: &str = "pending";
/// Status of a call a person approved.
pub const STATUS_APPROVED: &str = "approved";
/// Status of a call a person denied, or that was refused for lost access.
pub const STATUS_DENIED: &str = "denied";
/// Status of a call that was not decided within its lifetime.
pub const STATUS_EXPIRED: &str = "expired";
/// How long a pending call waits for a person.
pub const TTL_SECONDS: u64 = 24 * 60 * 60;

/// What claiming one pending approval did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The row does not exist.
    NotFound,
    /// The row was already decided or expired.
    NotPending(ai_approvals::Model),
    /// The row was past its expiry and is now `expired`.
    Expired(ai_approvals::Model),
    /// The row moved to the requested decision.
    Claimed(ai_approvals::Model),
}

/// Stores one pending mutating call with the exact arguments the model sent.
pub async fn create_pending(
    db: &DatabaseConnection,
    thread_id: i32,
    tool: &str,
    arguments: Value,
) -> Result<ai_approvals::Model, DbErr> {
    ai_approvals::ActiveModel {
        thread_id: Set(thread_id),
        tool: Set(tool.to_owned()),
        arguments: Set(arguments),
        status: Set(STATUS_PENDING.to_owned()),
        created_at: Set(crate::now()),
        expires_at: Set(crate::notifications::later(TTL_SECONDS)),
        ..Default::default()
    }
    .insert(db)
    .await
}

pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<ai_approvals::Model>, DbErr> {
    ai_approvals::Entity::find_by_id(id).one(db).await
}

/// Every approval of one thread, newest first.
pub async fn list_for_thread(
    db: &DatabaseConnection,
    thread_id: i32,
) -> Result<Vec<ai_approvals::Model>, DbErr> {
    ai_approvals::Entity::find()
        .filter(ai_approvals::Column::ThreadId.eq(thread_id))
        .order_by_desc(ai_approvals::Column::Id)
        .all(db)
        .await
}

/// Every pending approval across all threads, newest first.
pub async fn list_pending(db: &DatabaseConnection) -> Result<Vec<ai_approvals::Model>, DbErr> {
    ai_approvals::Entity::find()
        .filter(ai_approvals::Column::Status.eq(STATUS_PENDING))
        .order_by_desc(ai_approvals::Column::Id)
        .all(db)
        .await
}

/// Moves every pending approval whose expiry is at or before `now` to
/// `expired` in one transaction. Returns only the rows this call changed.
pub async fn expire_overdue(
    db: &DatabaseConnection,
    now: &str,
) -> Result<Vec<ai_approvals::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let rows = ai_approvals::Entity::find()
        .filter(ai_approvals::Column::Status.eq(STATUS_PENDING))
        .filter(ai_approvals::Column::ExpiresAt.lte(now))
        .order_by_asc(ai_approvals::Column::Id)
        .all(&txn)
        .await?;
    let mut changed = Vec::with_capacity(rows.len());
    for row in rows {
        changed.push(update_row(&txn, row, STATUS_EXPIRED, None, None).await?);
    }
    txn.commit().await?;
    Ok(changed)
}

/// Claims a pending approval for `decision` (`approved` or `denied`) in one
/// immediate transaction. An expired row becomes `expired` and is never
/// claimed; a row already decided returns [`Claim::NotPending`].
pub async fn claim(
    db: &DatabaseConnection,
    id: i32,
    decision: &str,
    decided_by: &str,
    now: &str,
) -> Result<Claim, DbErr> {
    claim_with_error(db, id, decision, decided_by, now, None).await
}

/// Claims a pending approval and writes its status, decision and optional
/// safe error in one immediate transaction.
pub async fn claim_with_error(
    db: &DatabaseConnection,
    id: i32,
    decision: &str,
    decided_by: &str,
    now: &str,
    error: Option<&str>,
) -> Result<Claim, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(row) = ai_approvals::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(Claim::NotFound);
    };
    if row.status != STATUS_PENDING {
        return Ok(Claim::NotPending(row));
    }
    if row.expires_at.as_str() <= now {
        let updated = update_row(&txn, row, STATUS_EXPIRED, None, None).await?;
        txn.commit().await?;
        return Ok(Claim::Expired(updated));
    }
    let updated = update_row(&txn, row, decision, Some(decided_by), error).await?;
    txn.commit().await?;
    Ok(Claim::Claimed(updated))
}

/// Replaces the status and error of an already claimed approval.
pub async fn finish(
    db: &DatabaseConnection,
    id: i32,
    status: &str,
    error: Option<&str>,
) -> Result<Option<ai_approvals::Model>, DbErr> {
    let Some(row) = find(db, id).await? else {
        return Ok(None);
    };
    let mut active: ai_approvals::ActiveModel = row.into();
    active.status = Set(status.to_owned());
    active.error = Set(error.map(str::to_owned));
    active.update(db).await.map(Some)
}

async fn update_row(
    db: &impl ConnectionTrait,
    row: ai_approvals::Model,
    status: &str,
    decided_by: Option<&str>,
    error: Option<&str>,
) -> Result<ai_approvals::Model, DbErr> {
    let mut active: ai_approvals::ActiveModel = row.into();
    active.status = Set(status.to_owned());
    if let Some(user) = decided_by {
        active.decided_by = Set(Some(user.to_owned()));
        active.decided_at = Set(Some(crate::now()));
    }
    active.error = Set(error.map(str::to_owned));
    active.update(db).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::entities::ai_threads;
    use crate::testing::{insert_user, temp_db};

    const PAST: &str = "2026-01-01T00:00:00.000Z";
    const NOW: &str = "2026-01-02T00:00:00.000Z";
    const FUTURE: &str = "2026-02-01T00:00:00.000Z";

    async fn thread(db: &DatabaseConnection, user_id: &str) -> i32 {
        insert_user(db, user_id).await;
        ai_threads::ActiveModel {
            user_id: Set(user_id.to_owned()),
            title: Set("Chat".into()),
            provider_id: Set(None),
            created_at: Set(PAST.into()),
            updated_at: Set(PAST.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn a_pending_call_stores_exact_arguments_and_expires_in_a_day() {
        let (db, _dir) = temp_db().await;
        let thread_id = thread(&db, "u1").await;
        let args = json!({ "kind": "movie", "id": 7, "monitored": false });
        let row = create_pending(&db, thread_id, "set_monitored", args.clone())
            .await
            .unwrap();
        assert_eq!(row.status, STATUS_PENDING);
        assert_eq!(row.tool, "set_monitored");
        assert_eq!(row.arguments, args);
        assert!(row.expires_at > row.created_at);
        let listed = list_for_thread(&db, thread_id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, row.id);
    }

    #[tokio::test]
    async fn a_claim_wins_once_and_expired_rows_are_never_claimed() {
        let (db, _dir) = temp_db().await;
        let thread_id = thread(&db, "u1").await;
        let pending = create_pending(&db, thread_id, "set_monitored", json!({}))
            .await
            .unwrap();
        let claimed = claim(&db, pending.id, STATUS_APPROVED, "u1", NOW)
            .await
            .unwrap();
        let Claim::Claimed(row) = claimed else {
            panic!("expected a claim, got {claimed:?}");
        };
        assert_eq!(row.status, STATUS_APPROVED);
        assert_eq!(row.decided_by.as_deref(), Some("u1"));
        assert!(row.decided_at.is_some());
        assert!(matches!(
            claim(&db, pending.id, STATUS_DENIED, "u1", NOW)
                .await
                .unwrap(),
            Claim::NotPending(_)
        ));
        assert!(matches!(
            claim(&db, 999_999, STATUS_DENIED, "u1", NOW).await.unwrap(),
            Claim::NotFound
        ));

        let expired = create_pending(&db, thread_id, "grab_release", json!({ "id": "r1" }))
            .await
            .unwrap();
        let expired_id = expired.id;
        let mut active: ai_approvals::ActiveModel = expired.into();
        active.expires_at = Set(PAST.into());
        active.update(&db).await.unwrap();
        let result = claim(&db, expired_id, STATUS_APPROVED, "u1", NOW)
            .await
            .unwrap();
        let Claim::Expired(row) = result else {
            panic!("expected expiry, got {result:?}");
        };
        assert_eq!(row.status, STATUS_EXPIRED);
        assert!(row.decided_by.is_none());
    }

    #[tokio::test]
    async fn expire_overdue_only_changes_pending_rows_in_the_past() {
        let (db, _dir) = temp_db().await;
        let thread_id = thread(&db, "u1").await;
        let due = create_pending(&db, thread_id, "set_monitored", json!({}))
            .await
            .unwrap();
        let future = create_pending(&db, thread_id, "set_monitored", json!({ "id": 1 }))
            .await
            .unwrap();
        let decided = create_pending(&db, thread_id, "set_monitored", json!({ "id": 2 }))
            .await
            .unwrap();
        for (id, expiry) in [(due.id, PAST), (future.id, FUTURE), (decided.id, PAST)] {
            let row = find(&db, id).await.unwrap().unwrap();
            let mut active: ai_approvals::ActiveModel = row.into();
            active.expires_at = Set(expiry.into());
            active.update(&db).await.unwrap();
        }
        let row = find(&db, decided.id).await.unwrap().unwrap();
        let mut active: ai_approvals::ActiveModel = row.into();
        active.status = Set(STATUS_DENIED.into());
        active.update(&db).await.unwrap();

        let changed = expire_overdue(&db, NOW).await.unwrap();
        assert_eq!(
            changed.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![due.id]
        );
        assert_eq!(changed[0].status, STATUS_EXPIRED);
        assert!(expire_overdue(&db, NOW).await.unwrap().is_empty());
        assert_eq!(
            find(&db, due.id).await.unwrap().unwrap().status,
            STATUS_EXPIRED
        );
        assert_eq!(
            find(&db, future.id).await.unwrap().unwrap().status,
            STATUS_PENDING
        );
        assert_eq!(
            find(&db, decided.id).await.unwrap().unwrap().status,
            STATUS_DENIED
        );
        assert_eq!(
            list_pending(&db)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![future.id]
        );
    }

    #[tokio::test]
    async fn a_claim_with_error_writes_status_and_error_together() {
        let (db, _dir) = temp_db().await;
        let thread_id = thread(&db, "u1").await;
        let pending = create_pending(&db, thread_id, "set_monitored", json!({}))
            .await
            .unwrap();
        let Claim::Claimed(row) = claim_with_error(
            &db,
            pending.id,
            STATUS_DENIED,
            "u1",
            NOW,
            Some("missing permission `library:edit`"),
        )
        .await
        .unwrap() else {
            panic!("expected a claim");
        };
        assert_eq!(row.status, STATUS_DENIED);
        assert_eq!(
            row.error.as_deref(),
            Some("missing permission `library:edit`")
        );
        let stored = find(&db, pending.id).await.unwrap().unwrap();
        assert_eq!(stored.status, STATUS_DENIED);
        assert_eq!(
            stored.error.as_deref(),
            Some("missing permission `library:edit`")
        );
    }
}
