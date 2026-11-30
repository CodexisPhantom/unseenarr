//! Scheduled task state (docs/04-database.md, table `scheduled_tasks`).

use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set,
};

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
    let Some(row) = find(db, name).await? else {
        return Ok(());
    };
    let mut active: scheduled_tasks::ActiveModel = row.into();
    active.last_run_at = Set(Some(at.to_owned()));
    active.last_status = Set(Some("running".to_owned()));
    active.last_error = Set(None);
    active.update(db).await?;
    Ok(())
}

/// Stores the final status and the error, if any.
pub async fn mark_finished(
    db: &DatabaseConnection,
    name: &str,
    status: &str,
    error: Option<&str>,
) -> Result<(), DbErr> {
    let Some(row) = find(db, name).await? else {
        return Ok(());
    };
    let mut active: scheduled_tasks::ActiveModel = row.into();
    active.last_status = Set(Some(status.to_owned()));
    active.last_error = Set(error.map(str::to_owned));
    active.update(db).await?;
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
