//! AI chat threads and their streamed parts (ADR 0015, docs/04-database.md,
//! "AI chat tables"). Every query is scoped to the owning user where the API
//! needs that scope.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, Statement,
};

use crate::entities::{ai_approvals, ai_messages, ai_threads};

/// Default title of a new thread.
pub const DEFAULT_TITLE: &str = "New chat";
/// User message role.
pub const ROLE_USER: &str = "user";
/// Assistant message role.
pub const ROLE_ASSISTANT: &str = "assistant";
/// A complete user message part.
pub const KIND_MESSAGE: &str = "message";
/// One assistant text delta part.
pub const KIND_DELTA: &str = "delta";
/// The terminal part of a successful assistant turn.
pub const KIND_DONE: &str = "done";
/// The terminal part of a failed assistant turn; `content` is a safe message.
pub const KIND_ERROR: &str = "error";
/// The error text stored when a turn ended without a terminal part.
pub const INTERRUPTED_REPLY: &str = "The reply was interrupted.";

/// Every thread owned by `user_id`, most recently updated first.
pub async fn list_threads(
    db: &DatabaseConnection,
    user_id: &str,
) -> Result<Vec<ai_threads::Model>, DbErr> {
    ai_threads::Entity::find()
        .filter(ai_threads::Column::UserId.eq(user_id))
        .order_by_desc(ai_threads::Column::UpdatedAt)
        .order_by_desc(ai_threads::Column::Id)
        .all(db)
        .await
}

pub async fn find_thread(
    db: &DatabaseConnection,
    id: i32,
) -> Result<Option<ai_threads::Model>, DbErr> {
    ai_threads::Entity::find_by_id(id).one(db).await
}

/// The threads whose ids are in `ids`, in one query.
pub async fn find_threads(
    db: &DatabaseConnection,
    ids: &[i32],
) -> Result<Vec<ai_threads::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    ai_threads::Entity::find()
        .filter(ai_threads::Column::Id.is_in(ids.iter().copied()))
        .all(db)
        .await
}

/// The thread when `user_id` owns it; another user's thread is invisible.
pub async fn find_thread_for_user(
    db: &impl ConnectionTrait,
    id: i32,
    user_id: &str,
) -> Result<Option<ai_threads::Model>, DbErr> {
    ai_threads::Entity::find_by_id(id)
        .filter(ai_threads::Column::UserId.eq(user_id))
        .one(db)
        .await
}

pub async fn create_thread(
    db: &DatabaseConnection,
    user_id: &str,
    title: &str,
    provider_id: Option<i32>,
) -> Result<ai_threads::Model, DbErr> {
    let now = crate::now();
    ai_threads::ActiveModel {
        user_id: Set(user_id.to_owned()),
        title: Set(title.to_owned()),
        provider_id: Set(provider_id),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
}

pub async fn update_title(
    db: &DatabaseConnection,
    id: i32,
    user_id: &str,
    title: &str,
) -> Result<Option<ai_threads::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(thread) = find_thread_for_user(&txn, id, user_id).await? else {
        return Ok(None);
    };
    let mut active: ai_threads::ActiveModel = thread.into();
    active.title = Set(title.to_owned());
    active.updated_at = Set(crate::now());
    let thread = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(thread))
}

/// Deletes an owned thread and its parts. `false` when no owned row exists.
pub async fn delete_thread(db: &DatabaseConnection, id: i32, user_id: &str) -> Result<bool, DbErr> {
    Ok(ai_threads::Entity::delete_many()
        .filter(ai_threads::Column::Id.eq(id))
        .filter(ai_threads::Column::UserId.eq(user_id))
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

/// Deletes threads whose `updated_at` is older than `cutoff` and returns
/// the deleted thread ids. Their messages, approvals and usage links go with
/// them by cascade or set null.
pub async fn prune_threads_updated_before(
    db: &DatabaseConnection,
    cutoff: &str,
) -> Result<Vec<i32>, DbErr> {
    let ids: Vec<i32> = ai_threads::Entity::find()
        .filter(ai_threads::Column::UpdatedAt.lt(cutoff))
        .all(db)
        .await?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    if ids.is_empty() {
        return Ok(ids);
    }
    ai_threads::Entity::delete_many()
        .filter(ai_threads::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(ids)
}

/// Every part of a thread, oldest first.
pub async fn parts(
    db: &DatabaseConnection,
    thread_id: i32,
) -> Result<Vec<ai_messages::Model>, DbErr> {
    ai_messages::Entity::find()
        .filter(ai_messages::Column::ThreadId.eq(thread_id))
        .order_by_asc(ai_messages::Column::Seq)
        .all(db)
        .await
}

/// The latest stored part of a thread, if any.
pub async fn last_part(
    db: &impl ConnectionTrait,
    thread_id: i32,
) -> Result<Option<ai_messages::Model>, DbErr> {
    ai_messages::Entity::find()
        .filter(ai_messages::Column::ThreadId.eq(thread_id))
        .order_by_desc(ai_messages::Column::Seq)
        .one(db)
        .await
}

/// Appends an `error` part when a thread's latest part is a user message or
/// an assistant delta with no terminal `done` or `error` after it, unless that
/// turn waits for an approval. Returns whether one was added.
pub async fn close_orphaned_turn(db: &DatabaseConnection, thread_id: i32) -> Result<bool, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(thread) = ai_threads::Entity::find_by_id(thread_id).one(&txn).await? else {
        return Ok(false);
    };
    let Some(last) = last_part(&txn, thread_id).await? else {
        return Ok(false);
    };
    let unclosed = (last.role == ROLE_USER && last.kind == KIND_MESSAGE)
        || (last.role == ROLE_ASSISTANT && last.kind == KIND_DELTA);
    if !unclosed {
        return Ok(false);
    }
    let seq = last.seq + 1;
    let asked_at = if last.role == ROLE_USER && last.kind == KIND_MESSAGE {
        Some(last.created_at)
    } else {
        ai_messages::Entity::find()
            .filter(ai_messages::Column::ThreadId.eq(thread_id))
            .filter(ai_messages::Column::Role.eq(ROLE_USER))
            .filter(ai_messages::Column::Kind.eq(KIND_MESSAGE))
            .order_by_desc(ai_messages::Column::Seq)
            .one(&txn)
            .await?
            .map(|asked| asked.created_at)
    };
    // Only an unexpired pending approval of the cut-off turn counts: an older
    // one must not hide that a later message got no reply. A rule thread has
    // no user message, so any pending unexpired approval keeps it waiting.
    let mut waiting = ai_approvals::Entity::find()
        .filter(ai_approvals::Column::ThreadId.eq(thread_id))
        .filter(ai_approvals::Column::Status.eq(crate::ai_approvals::STATUS_PENDING))
        .filter(ai_approvals::Column::ExpiresAt.gt(crate::now()));
    if let Some(asked_at) = asked_at {
        // Timestamps have millisecond precision, so an approval created in the
        // same millisecond as the user message counts as part of this turn.
        waiting = waiting.filter(ai_approvals::Column::CreatedAt.gte(asked_at));
    }
    if waiting.one(&txn).await?.is_some() {
        return Ok(false);
    }
    insert_part(
        &txn,
        thread,
        seq,
        ROLE_ASSISTANT,
        KIND_ERROR,
        INTERRUPTED_REPLY,
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Closes every orphaned turn left by a previous process. Returns how many
/// threads got an `error` part.
pub async fn close_orphaned_turns(db: &DatabaseConnection) -> Result<usize, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT m.thread_id AS thread_id FROM ai_messages m \
             WHERE m.seq = (SELECT MAX(l.seq) FROM ai_messages l WHERE l.thread_id = m.thread_id) \
               AND ((m.role = ? AND m.kind = ?) OR (m.role = ? AND m.kind = ?))",
            [
                ROLE_USER.into(),
                KIND_MESSAGE.into(),
                ROLE_ASSISTANT.into(),
                KIND_DELTA.into(),
            ],
        ))
        .await?;
    let mut closed = 0;
    for row in rows {
        let thread_id: i32 = row.try_get("", "thread_id")?;
        if close_orphaned_turn(db, thread_id).await? {
            closed += 1;
        }
    }
    Ok(closed)
}

/// Stored parts after `after_seq`, oldest first, at most `limit` rows.
pub async fn parts_after(
    db: &DatabaseConnection,
    thread_id: i32,
    after_seq: i64,
    limit: u64,
) -> Result<Vec<ai_messages::Model>, DbErr> {
    ai_messages::Entity::find()
        .filter(ai_messages::Column::ThreadId.eq(thread_id))
        .filter(ai_messages::Column::Seq.gt(after_seq))
        .order_by_asc(ai_messages::Column::Seq)
        .limit(limit)
        .all(db)
        .await
}

/// Appends one part with the next per-thread `seq` and bumps the thread's
/// `updated_at`, all in one immediate transaction so concurrent writers
/// cannot reuse a sequence number. `None` when the thread no longer exists.
pub async fn append_part(
    db: &DatabaseConnection,
    thread_id: i32,
    role: &str,
    kind: &str,
    content: &str,
) -> Result<Option<ai_messages::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(thread) = ai_threads::Entity::find_by_id(thread_id).one(&txn).await? else {
        return Ok(None);
    };
    let last = ai_messages::Entity::find()
        .filter(ai_messages::Column::ThreadId.eq(thread_id))
        .order_by_desc(ai_messages::Column::Seq)
        .one(&txn)
        .await?;
    let seq = last.map_or(1, |row| row.seq + 1);
    let inserted = insert_part(&txn, thread, seq, role, kind, content).await?;
    txn.commit().await?;
    Ok(Some(inserted))
}

async fn insert_part(
    db: &impl ConnectionTrait,
    thread: ai_threads::Model,
    seq: i64,
    role: &str,
    kind: &str,
    content: &str,
) -> Result<ai_messages::Model, DbErr> {
    let now = crate::now();
    let inserted = ai_messages::ActiveModel {
        thread_id: Set(thread.id),
        seq: Set(seq),
        role: Set(role.to_owned()),
        kind: Set(kind.to_owned()),
        content: Set(content.to_owned()),
        created_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(db)
    .await?;
    let mut active: ai_threads::ActiveModel = thread.into();
    active.updated_at = Set(now);
    active.update(db).await?;
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{insert_user, temp_db};

    #[tokio::test]
    async fn threads_are_owned_and_parts_have_increasing_seq() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let first = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        let second = create_thread(&db, "u2", "Other", None).await.unwrap();

        let listed = list_threads(&db, "u1").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, first.id);
        assert!(
            find_thread_for_user(&db, second.id, "u1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            find_thread_for_user(&db, first.id, "u1")
                .await
                .unwrap()
                .is_some()
        );

        let user = append_part(&db, first.id, ROLE_USER, KIND_MESSAGE, "hello")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user.seq, 1);
        let delta = append_part(&db, first.id, ROLE_ASSISTANT, KIND_DELTA, "hi")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delta.seq, 2);
        assert_eq!(
            parts_after(&db, first.id, 1, 10)
                .await
                .unwrap()
                .iter()
                .map(|part| part.seq)
                .collect::<Vec<_>>(),
            [2]
        );
        assert_eq!(parts(&db, first.id).await.unwrap().len(), 2);

        assert!(!delete_thread(&db, first.id, "u2").await.unwrap());
        assert!(delete_thread(&db, first.id, "u1").await.unwrap());
        assert!(parts(&db, first.id).await.unwrap().is_empty());
        assert!(
            append_part(&db, first.id, ROLE_USER, KIND_MESSAGE, "gone")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn orphaned_turns_get_one_error_part() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "hello")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "Hel")
            .await
            .unwrap()
            .unwrap();
        assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2].kind, KIND_ERROR);
        assert_eq!(parts[2].content, INTERRUPTED_REPLY);
        // A second pass finds the error part as the latest one and adds nothing.
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());
        assert_eq!(close_orphaned_turns(&db).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn an_orphaned_user_message_gets_one_error_part() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "hello")
            .await
            .unwrap()
            .unwrap();
        assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].role, ROLE_ASSISTANT);
        assert_eq!(parts[1].kind, KIND_ERROR);
        assert_eq!(parts[1].content, INTERRUPTED_REPLY);
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());
    }

    #[tokio::test]
    async fn an_orphaned_turn_waiting_for_approval_is_left_alone() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
            .await
            .unwrap()
            .unwrap();
        crate::ai_approvals::create_pending(
            &db,
            thread.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());
        assert_eq!(close_orphaned_turns(&db).await.unwrap(), 0);
        assert_eq!(parts(&db, thread.id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_orphaned_delta_waiting_for_approval_is_left_alone() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "I will")
            .await
            .unwrap()
            .unwrap();
        crate::ai_approvals::create_pending(
            &db,
            thread.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());
        assert_eq!(close_orphaned_turns(&db).await.unwrap(), 0);
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].kind, KIND_DELTA);
    }

    #[tokio::test]
    async fn a_pending_approval_from_the_previous_turn_does_not_hide_a_cut_off_turn() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "first")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "waiting")
            .await
            .unwrap()
            .unwrap();
        let approval = crate::ai_approvals::create_pending(
            &db,
            thread.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        let approval_id = approval.id;
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());

        let mut row: ai_approvals::ActiveModel = approval.into();
        row.created_at = Set("2000-01-01T00:00:00.000Z".into());
        row.update(&db).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "second")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "half")
            .await
            .unwrap()
            .unwrap();

        assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[4].seq, 5);
        assert_eq!(parts[4].kind, KIND_ERROR);
        assert_eq!(parts[4].content, INTERRUPTED_REPLY);
        let stored = crate::ai_approvals::find(&db, approval_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, crate::ai_approvals::STATUS_PENDING);
    }

    #[tokio::test]
    async fn a_rule_thread_closes_an_orphaned_delta_without_an_approval() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", "Rule", None).await.unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "partial")
            .await
            .unwrap()
            .unwrap();
        assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].kind, KIND_ERROR);
        assert_eq!(parts[1].content, INTERRUPTED_REPLY);
    }

    #[tokio::test]
    async fn a_rule_thread_waits_for_a_pending_approval_without_a_user_message() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", "Rule", None).await.unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "partial")
            .await
            .unwrap()
            .unwrap();
        crate::ai_approvals::create_pending(
            &db,
            thread.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        assert!(!close_orphaned_turn(&db, thread.id).await.unwrap());
        assert_eq!(close_orphaned_turns(&db).await.unwrap(), 0);
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, KIND_DELTA);
    }

    #[tokio::test]
    async fn denied_and_expired_approvals_do_not_hide_an_interrupted_turn() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        for status in [
            crate::ai_approvals::STATUS_DENIED,
            crate::ai_approvals::STATUS_EXPIRED,
        ] {
            let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
            append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
                .await
                .unwrap()
                .unwrap();
            let approval = crate::ai_approvals::create_pending(
                &db,
                thread.id,
                "delete_movie",
                serde_json::json!({ "id": 1 }),
            )
            .await
            .unwrap();
            let mut row: ai_approvals::ActiveModel = approval.into();
            row.status = Set(status.to_owned());
            row.update(&db).await.unwrap();
            assert!(
                close_orphaned_turn(&db, thread.id).await.unwrap(),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn an_older_or_expired_approval_does_not_hide_an_interrupted_turn() {
        const PAST: &str = "2000-01-01T00:00:00.000Z";
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        for (created_at, expires_at) in [(Some(PAST), None), (None, Some(PAST))] {
            let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
            append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
                .await
                .unwrap()
                .unwrap();
            let approval = crate::ai_approvals::create_pending(
                &db,
                thread.id,
                "delete_movie",
                serde_json::json!({ "id": 1 }),
            )
            .await
            .unwrap();
            let mut row: ai_approvals::ActiveModel = approval.into();
            if let Some(at) = created_at {
                row.created_at = Set(at.to_owned());
            }
            if let Some(at) = expires_at {
                row.expires_at = Set(at.to_owned());
            }
            row.update(&db).await.unwrap();
            assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        }
    }

    #[tokio::test]
    async fn a_stop_after_a_decided_tool_call_gets_the_error_part() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
            .await
            .unwrap()
            .unwrap();
        let approval = crate::ai_approvals::create_pending(
            &db,
            thread.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        crate::ai_approvals::claim(
            &db,
            approval.id,
            crate::ai_approvals::STATUS_APPROVED,
            "u1",
            &crate::now(),
        )
        .await
        .unwrap();
        assert!(close_orphaned_turn(&db, thread.id).await.unwrap());
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].kind, KIND_ERROR);
        assert_eq!(parts[1].content, INTERRUPTED_REPLY);
    }

    #[tokio::test]
    async fn concurrent_closes_add_one_error_part() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "hello")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "Hel")
            .await
            .unwrap()
            .unwrap();
        let (first, second) = tokio::join!(
            close_orphaned_turn(&db, thread.id),
            close_orphaned_turn(&db, thread.id)
        );
        let results = [first.unwrap(), second.unwrap()];
        assert_eq!(results.iter().filter(|closed| **closed).count(), 1);
        let parts = parts(&db, thread.id).await.unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            parts.iter().filter(|part| part.kind == KIND_ERROR).count(),
            1
        );
    }

    #[tokio::test]
    async fn a_held_approval_insert_is_seen_before_closing() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "delete it")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "I will")
            .await
            .unwrap()
            .unwrap();
        let hold = crate::begin_immediate(&db).await.unwrap();
        ai_approvals::ActiveModel {
            thread_id: Set(thread.id),
            tool: Set("delete_movie".into()),
            arguments: Set(serde_json::json!({ "id": 1 })),
            status: Set(crate::ai_approvals::STATUS_PENDING.into()),
            created_at: Set(crate::now()),
            expires_at: Set(crate::notifications::later(
                crate::ai_approvals::TTL_SECONDS,
            )),
            ..Default::default()
        }
        .insert(&hold)
        .await
        .unwrap();
        let task_db = db.clone();
        let thread_id = thread.id;
        let closing = tokio::spawn(async move { close_orphaned_turn(&task_db, thread_id).await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        hold.commit().await.unwrap();
        assert!(!closing.await.unwrap().unwrap());
        assert_eq!(parts(&db, thread.id).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn closing_orphans_leaves_complete_turns_alone() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        append_part(&db, thread.id, ROLE_USER, KIND_MESSAGE, "hello")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DELTA, "Hi")
            .await
            .unwrap()
            .unwrap();
        append_part(&db, thread.id, ROLE_ASSISTANT, KIND_DONE, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(close_orphaned_turns(&db).await.unwrap(), 0);
        assert_eq!(parts(&db, thread.id).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn update_title_is_owner_scoped() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let thread = create_thread(&db, "u1", DEFAULT_TITLE, None).await.unwrap();
        assert!(
            update_title(&db, thread.id, "u2", "hijack")
                .await
                .unwrap()
                .is_none()
        );
        let renamed = update_title(&db, thread.id, "u1", "Renamed")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.title, "Renamed");
    }

    #[tokio::test]
    async fn prunes_only_threads_older_than_the_cutoff() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let old = create_thread(&db, "u1", "Old", None).await.unwrap();
        let fresh = create_thread(&db, "u1", "Fresh", None).await.unwrap();
        append_part(&db, old.id, ROLE_USER, KIND_MESSAGE, "Hello")
            .await
            .unwrap()
            .unwrap();
        crate::ai_approvals::create_pending(
            &db,
            old.id,
            "delete_movie",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .unwrap();
        let mut active: ai_threads::ActiveModel = old.clone().into();
        active.updated_at = Set("2020-01-01T00:00:00.000Z".into());
        active.update(&db).await.unwrap();

        assert_eq!(
            prune_threads_updated_before(&db, "2026-01-01T00:00:00.000Z")
                .await
                .unwrap(),
            vec![old.id]
        );
        assert!(find_thread(&db, old.id).await.unwrap().is_none());
        assert!(find_thread(&db, fresh.id).await.unwrap().is_some());
        assert!(parts(&db, old.id).await.unwrap().is_empty());
        assert!(
            crate::ai_approvals::list_for_thread(&db, old.id)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
