//! AI chat threads and their streamed parts (ADR 0015, docs/04-database.md,
//! "AI chat tables"). Every query is scoped to the owning user where the API
//! needs that scope.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use crate::entities::{ai_messages, ai_threads};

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

/// The thread when `user_id` owns it; another user's thread is invisible.
pub async fn find_thread_for_user(
    db: &DatabaseConnection,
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
    let Some(thread) = find_thread_for_user(db, id, user_id).await? else {
        return Ok(None);
    };
    let mut active: ai_threads::ActiveModel = thread.into();
    active.title = Set(title.to_owned());
    active.updated_at = Set(crate::now());
    Ok(Some(active.update(db).await?))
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
    let now = crate::now();
    let inserted = ai_messages::ActiveModel {
        thread_id: Set(thread_id),
        seq: Set(seq),
        role: Set(role.to_owned()),
        kind: Set(kind.to_owned()),
        content: Set(content.to_owned()),
        created_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut active: ai_threads::ActiveModel = thread.into();
    active.updated_at = Set(now);
    active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(inserted))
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
}
