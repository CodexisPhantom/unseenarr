//! Scheduled task state (docs/04-database.md, table `scheduled_tasks`).

use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, Set};

use crate::entities::scheduled_tasks;

/// Every registered task, ordered by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<scheduled_tasks::Model>, DbErr> {
    scheduled_tasks::Entity::find()
        .order_by_asc(scheduled_tasks::Column::Name)
        .all(db)
        .await
}

pub async fn find(
    db: &DatabaseConnection,
    name: &str,
) -> Result<Option<scheduled_tasks::Model>, DbErr> {
    scheduled_tasks::Entity::find_by_id(name.to_owned())
        .one(db)
        .await
}

/// Adds the row when it is missing and refreshes its interval otherwise. The
/// last run fields are kept.
pub async fn upsert(
    db: &DatabaseConnection,
    name: &str,
    interval_seconds: u64,
) -> Result<(), DbErr> {
    let interval = i32::try_from(interval_seconds.max(1)).unwrap_or(i32::MAX);
    scheduled_tasks::Entity::insert(scheduled_tasks::ActiveModel {
        name: Set(name.to_owned()),
        interval_seconds: Set(interval),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(scheduled_tasks::Column::Name)
            .update_column(scheduled_tasks::Column::IntervalSeconds)
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// The task started at `at`; it has no result yet.
pub async fn mark_running(db: &DatabaseConnection, name: &str, at: &str) -> Result<(), DbErr> {
    scheduled_tasks::Entity::update_many()
        .col_expr(
            scheduled_tasks::Column::LastRunAt,
            sea_orm::sea_query::Expr::value(Some(at.to_owned())),
        )
        .col_expr(
            scheduled_tasks::Column::LastStatus,
            sea_orm::sea_query::Expr::value(Some("running".to_owned())),
        )
        .col_expr(
            scheduled_tasks::Column::LastError,
            sea_orm::sea_query::Expr::value(Option::<String>::None),
        )
        .filter(scheduled_tasks::Column::Name.eq(name))
        .exec(db)
        .await?;
    Ok(())
}

/// Marks every row still at `running` as failed. Startup calls this before
/// it registers tasks. A row at `running` at that point belongs to a run the
/// previous process did not finish, so the status would otherwise stay
/// `running` until the task next finishes a run. Rows for tasks that are no
/// longer registered recover the same way. Returns how many rows changed.
pub async fn recover_stale_running(db: &DatabaseConnection) -> Result<u64, DbErr> {
    recover_stale_running_with_message(db, "Interrupted by a restart.").await
}

/// Like [`recover_stale_running`], but records `message` as the `last_error`
/// of the recovered rows. Shutdown passes its own wording, so a run
/// interrupted by shutdown is not reported as interrupted by a restart.
pub async fn recover_stale_running_with_message(
    db: &DatabaseConnection,
    message: &str,
) -> Result<u64, DbErr> {
    let result = scheduled_tasks::Entity::update_many()
        .col_expr(
            scheduled_tasks::Column::LastStatus,
            sea_orm::sea_query::Expr::value("failed"),
        )
        .col_expr(
            scheduled_tasks::Column::LastError,
            sea_orm::sea_query::Expr::value(message),
        )
        .filter(scheduled_tasks::Column::LastStatus.eq("running"))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

/// Stores the final status and the error, if any.
pub async fn mark_finished(
    db: &DatabaseConnection,
    name: &str,
    status: &str,
    error: Option<&str>,
) -> Result<(), DbErr> {
    scheduled_tasks::Entity::update_many()
        .col_expr(
            scheduled_tasks::Column::LastStatus,
            sea_orm::sea_query::Expr::value(Some(status.to_owned())),
        )
        .col_expr(
            scheduled_tasks::Column::LastError,
            sea_orm::sea_query::Expr::value(error.map(str::to_owned)),
        )
        .filter(scheduled_tasks::Column::Name.eq(name))
        .exec(db)
        .await?;
    Ok(())
}

/// Records the interval the next run uses.
pub async fn set_interval(
    db: &DatabaseConnection,
    name: &str,
    interval_seconds: u64,
) -> Result<(), DbErr> {
    let interval = i32::try_from(interval_seconds.max(1)).unwrap_or(i32::MAX);
    scheduled_tasks::Entity::update_many()
        .col_expr(
            scheduled_tasks::Column::IntervalSeconds,
            sea_orm::sea_query::Expr::value(interval),
        )
        .filter(scheduled_tasks::Column::Name.eq(name))
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    #[tokio::test]
    async fn upsert_inserts_then_updates_interval_and_lists_by_name() {
        let (db, _dir) = temp_db().await;
        upsert(&db, "b.task", 60).await.unwrap();
        upsert(&db, "a.task", 120).await.unwrap();

        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "a.task");
        assert_eq!(rows[0].interval_seconds, 120);
        assert_eq!(rows[1].name, "b.task");
        assert!(find(&db, "missing").await.unwrap().is_none());

        upsert(&db, "a.task", 30).await.unwrap();
        let row = find(&db, "a.task").await.unwrap().unwrap();
        assert_eq!(row.interval_seconds, 30);
        // A zero interval is clamped, never stored.
        upsert(&db, "a.task", 0).await.unwrap();
        assert_eq!(
            find(&db, "a.task").await.unwrap().unwrap().interval_seconds,
            1
        );
    }

    #[tokio::test]
    async fn mark_running_and_finished_update_the_row_and_missing_is_a_noop() {
        let (db, _dir) = temp_db().await;
        mark_running(&db, "missing", "2026-01-01T00:00:00.000Z")
            .await
            .unwrap();
        mark_finished(&db, "missing", "failed", Some("boom"))
            .await
            .unwrap();
        set_interval(&db, "missing", 10).await.unwrap();
        assert!(find(&db, "missing").await.unwrap().is_none());

        upsert(&db, "job", 60).await.unwrap();
        mark_finished(&db, "job", "failed", Some("boom"))
            .await
            .unwrap();
        mark_running(&db, "job", "2026-01-02T00:00:00.000Z")
            .await
            .unwrap();
        let row = find(&db, "job").await.unwrap().unwrap();
        assert_eq!(row.last_run_at.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        assert_eq!(row.last_status.as_deref(), Some("running"));
        assert_eq!(row.last_error, None);

        mark_finished(&db, "job", "ok", None).await.unwrap();
        let row = find(&db, "job").await.unwrap().unwrap();
        assert_eq!(row.last_status.as_deref(), Some("ok"));
        assert_eq!(row.last_error, None);

        // Re-upserting the interval keeps the last run fields.
        upsert(&db, "job", 45).await.unwrap();
        let row = find(&db, "job").await.unwrap().unwrap();
        assert_eq!(row.interval_seconds, 45);
        assert_eq!(row.last_status.as_deref(), Some("ok"));

        set_interval(&db, "job", 90).await.unwrap();
        assert_eq!(
            find(&db, "job").await.unwrap().unwrap().interval_seconds,
            90
        );
    }

    #[tokio::test]
    async fn recover_stale_running_marks_only_running_rows_failed() {
        let (db, _dir) = temp_db().await;
        upsert(&db, "interrupted", 60).await.unwrap();
        mark_running(&db, "interrupted", "2026-01-01T00:00:00.000Z")
            .await
            .unwrap();
        upsert(&db, "orphan", 60).await.unwrap();
        mark_running(&db, "orphan", "2026-01-01T01:00:00.000Z")
            .await
            .unwrap();
        upsert(&db, "finished", 60).await.unwrap();
        mark_finished(&db, "finished", "ok", None).await.unwrap();

        assert_eq!(recover_stale_running(&db).await.unwrap(), 2);

        let row = find(&db, "interrupted").await.unwrap().unwrap();
        assert_eq!(row.last_status.as_deref(), Some("failed"));
        assert_eq!(row.last_error.as_deref(), Some("Interrupted by a restart."));
        assert_eq!(row.last_run_at.as_deref(), Some("2026-01-01T00:00:00.000Z"));
        let orphan = find(&db, "orphan").await.unwrap().unwrap();
        assert_eq!(orphan.last_status.as_deref(), Some("failed"));
        let finished = find(&db, "finished").await.unwrap().unwrap();
        assert_eq!(finished.last_status.as_deref(), Some("ok"));

        // A second startup finds nothing left to recover.
        assert_eq!(recover_stale_running(&db).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn recover_stale_running_with_message_records_the_given_error() {
        let (db, _dir) = temp_db().await;
        upsert(&db, "interrupted", 60).await.unwrap();
        mark_running(&db, "interrupted", "2026-01-01T00:00:00.000Z")
            .await
            .unwrap();

        assert_eq!(
            recover_stale_running_with_message(&db, "Interrupted by shutdown.")
                .await
                .unwrap(),
            1
        );

        let row = find(&db, "interrupted").await.unwrap().unwrap();
        assert_eq!(row.last_status.as_deref(), Some("failed"));
        assert_eq!(row.last_error.as_deref(), Some("Interrupted by shutdown."));
    }

    #[tokio::test]
    async fn recover_stale_running_on_an_empty_table_changes_nothing() {
        let (db, _dir) = temp_db().await;
        assert_eq!(recover_stale_running(&db).await.unwrap(), 0);
    }
}
