//! Import exclusions (docs/04-database.md, "System tables", issue #355).
//!
//! A deleted movie or show that the caller asked to exclude is recorded
//! here by its provider ids, so no later add path (native, compat, instance
//! import, library adoption or a monitored collection) silently re-adds it.
//! Movies match on TMDB id; shows match on either TMDB or TVDB id, because
//! the add paths know one or the other. Excluding twice is a no-op.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder, Set, SqlErr,
};

use crate::entities::import_exclusions;

/// The `kind` of a movie exclusion row.
pub const MOVIE: &str = "movie";
/// The `kind` of a show exclusion row.
pub const SHOW: &str = "show";

/// The exclusion row matching a movie TMDB id or a show's ids, if any.
async fn matching<C: ConnectionTrait>(
    db: &C,
    kind: &str,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
) -> Result<Option<import_exclusions::Model>, DbErr> {
    let mut ids: Option<Condition> = None;
    for (column, id) in [
        (import_exclusions::Column::TmdbId, tmdb_id),
        (import_exclusions::Column::TvdbId, tvdb_id),
    ] {
        if let Some(id) = id.filter(|id| *id != 0) {
            ids = Some(match ids {
                Some(existing) => existing.add(column.eq(id)),
                None => Condition::any().add(column.eq(id)),
            });
        }
    }
    let Some(ids) = ids else {
        return Ok(None);
    };
    import_exclusions::Entity::find()
        .filter(import_exclusions::Column::Kind.eq(kind))
        .filter(ids)
        .one(db)
        .await
}

async fn exclude(
    db: &impl ConnectionTrait,
    kind: &str,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    title: &str,
) -> Result<(), DbErr> {
    if matching(db, kind, tmdb_id, tvdb_id).await?.is_some() {
        return Ok(());
    }
    let inserted = import_exclusions::ActiveModel {
        kind: Set(kind.to_owned()),
        tmdb_id: Set(tmdb_id.filter(|id| *id != 0)),
        tvdb_id: Set(tvdb_id.filter(|id| *id != 0)),
        title: Set(title.to_owned()),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await;
    // A concurrent insert of the same exclusion trips the unique indexes;
    // the row exists either way, which is all the caller needs.
    match inserted {
        Ok(_) => Ok(()),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Records a movie on the exclusion list by TMDB id.
pub async fn exclude_movie(
    db: &impl ConnectionTrait,
    tmdb_id: i32,
    title: &str,
) -> Result<(), DbErr> {
    exclude(db, MOVIE, Some(tmdb_id), None, title).await
}

/// Records a show on the exclusion list by whichever provider ids it has.
pub async fn exclude_show(
    db: &impl ConnectionTrait,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    title: &str,
) -> Result<(), DbErr> {
    exclude(db, SHOW, tmdb_id, tvdb_id, title).await
}

/// Whether a movie with this TMDB id is on the exclusion list.
pub async fn is_movie_excluded<C: ConnectionTrait>(db: &C, tmdb_id: i32) -> Result<bool, DbErr> {
    Ok(matching(db, MOVIE, Some(tmdb_id), None).await?.is_some())
}

/// Whether a show with either of these ids is on the exclusion list. A
/// `Some(0)` id means "absent", as the shows metadata uses it.
pub async fn is_show_excluded<C: ConnectionTrait>(
    db: &C,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
) -> Result<bool, DbErr> {
    Ok(matching(db, SHOW, tmdb_id, tvdb_id).await?.is_some())
}

/// Every exclusion, by kind then title.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<import_exclusions::Model>, DbErr> {
    import_exclusions::Entity::find()
        .order_by_asc(import_exclusions::Column::Kind)
        .order_by_asc(import_exclusions::Column::Title)
        .order_by_asc(import_exclusions::Column::Id)
        .all(db)
        .await
}

/// Removes one exclusion. Returns whether a row was removed.
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<bool, DbErr> {
    Ok(import_exclusions::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    #[tokio::test]
    async fn a_movie_exclusion_matches_by_tmdb_id_and_is_idempotent() {
        let (db, _dir) = temp_db().await;
        assert!(!is_movie_excluded(&db, 603).await.unwrap());

        exclude_movie(&db, 603, "The Matrix").await.unwrap();
        exclude_movie(&db, 603, "The Matrix").await.unwrap();
        assert!(is_movie_excluded(&db, 603).await.unwrap());
        assert!(!is_movie_excluded(&db, 604).await.unwrap());

        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, MOVIE);
        assert_eq!(rows[0].tmdb_id, Some(603));
        assert_eq!(rows[0].tvdb_id, None);
        assert_eq!(rows[0].title, "The Matrix");

        assert!(delete(&db, rows[0].id).await.unwrap());
        assert!(!delete(&db, rows[0].id).await.unwrap());
        assert!(!is_movie_excluded(&db, 603).await.unwrap());
    }

    #[tokio::test]
    async fn a_show_exclusion_matches_on_either_id() {
        let (db, _dir) = temp_db().await;
        exclude_show(&db, Some(1001), Some(2001), "Test Show")
            .await
            .unwrap();
        // Again by the other id alone: still one row.
        exclude_show(&db, Some(1001), None, "Test Show")
            .await
            .unwrap();

        assert!(is_show_excluded(&db, Some(1001), None).await.unwrap());
        assert!(is_show_excluded(&db, None, Some(2001)).await.unwrap());
        assert!(is_show_excluded(&db, Some(0), Some(2001)).await.unwrap());
        assert!(!is_show_excluded(&db, Some(9999), Some(8888)).await.unwrap());
        assert!(!is_show_excluded(&db, None, None).await.unwrap());
        // A show exclusion never matches a movie add, and the other way round.
        assert!(!is_movie_excluded(&db, 1001).await.unwrap());

        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, SHOW);
        assert_eq!(rows[0].tmdb_id, Some(1001));
        assert_eq!(rows[0].tvdb_id, Some(2001));
    }
}
