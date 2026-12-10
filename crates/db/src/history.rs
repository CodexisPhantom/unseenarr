//! History: what happened to a movie, kept for the activity view
//! (docs/04-database.md).

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set,
};

use crate::entities::history;

/// Records that a release was sent to a download client. `data` is the JSON
/// payload the activity view shows.
pub async fn record_grabbed(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "grabbed", data).await
}

/// Records that a TV release was sent to a download client.
pub async fn record_grabbed_show(
    db: &DatabaseConnection,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "grabbed", data).await
}

/// Records that a completed download was imported into the library.
pub async fn record_imported(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "imported", data).await
}

/// Records that a TV download was imported into the library.
pub async fn record_imported_show(
    db: &DatabaseConnection,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "imported", data).await
}

/// The imported entries of a movie, oldest first.
pub async fn imported(
    db: &DatabaseConnection,
    movie_id: i32,
) -> Result<Vec<history::Model>, DbErr> {
    history::Entity::find()
        .filter(history::Column::MovieId.eq(movie_id))
        .filter(history::Column::Event.eq("imported"))
        .order_by_asc(history::Column::Id)
        .all(db)
        .await
}

async fn record(
    db: &DatabaseConnection,
    movie_id: Option<i32>,
    event: &str,
    data: String,
) -> Result<history::Model, DbErr> {
    history::ActiveModel {
        movie_id: Set(movie_id),
        event: Set(event.into()),
        data: Set(data),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await
}
