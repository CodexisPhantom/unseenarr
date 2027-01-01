//! Tags (docs/04-database.md, "Library tables").

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryOrder, Set,
    SqlErr, Statement,
};

use crate::entities::tags;

#[derive(Debug)]
pub enum TagError {
    NotFound,
    LabelTaken,
    /// A movie, show, indexer or download client carries the tag.
    InUse,
    Db(DbErr),
}

impl From<DbErr> for TagError {
    fn from(error: DbErr) -> Self {
        if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) {
            Self::LabelTaken
        } else {
            Self::Db(error)
        }
    }
}

/// Every tag, by label.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<tags::Model>, DbErr> {
    tags::Entity::find()
        .order_by_asc(tags::Column::Label)
        .all(db)
        .await
}

pub async fn create(db: &DatabaseConnection, label: String) -> Result<tags::Model, TagError> {
    Ok(tags::ActiveModel {
        label: Set(label),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

pub async fn rename(
    db: &DatabaseConnection,
    id: i32,
    label: String,
) -> Result<tags::Model, TagError> {
    let txn = crate::begin_immediate(db).await?;
    let mut tag: tags::ActiveModel = tags::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(TagError::NotFound)?
        .into();
    tag.label = Set(label);
    let tag = tag.update(&txn).await?;
    txn.commit().await?;
    Ok(tag)
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<tags::Model>, DbErr> {
    tags::Entity::find_by_id(id).one(db).await
}

/// Deletes a tag that nothing carries. A tag a movie, show, indexer or
/// download client carries blocks the delete instead of losing the link
/// (and, for an indexer or client, silently widening what it serves).
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), TagError> {
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            r#"DELETE FROM tags WHERE id = ?
               AND NOT EXISTS (SELECT 1 FROM movie_tags WHERE tag_id = ?)
               AND NOT EXISTS (SELECT 1 FROM show_tags WHERE tag_id = ?)
               AND NOT EXISTS (SELECT 1 FROM indexer_tags WHERE tag_id = ?)
               AND NOT EXISTS (SELECT 1 FROM download_client_tags WHERE tag_id = ?)
               AND NOT EXISTS (SELECT 1 FROM indexer_app_tags WHERE tag_id = ?)"#,
            [
                id.into(),
                id.into(),
                id.into(),
                id.into(),
                id.into(),
                id.into(),
            ],
        ))
        .await?;
    if result.rows_affected() == 0 {
        if tags::Entity::find_by_id(id).one(db).await?.is_none() {
            return Err(TagError::NotFound);
        }
        return Err(TagError::InUse);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{
        download_client_tags, download_clients, indexer_tags, indexers, movie_tags, movies,
        root_folders, show_tags, shows,
    };
    use crate::testing::temp_db;
    use sea_orm::{ColumnTrait, QueryFilter};

    #[tokio::test]
    async fn create_rename_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let b = create(&db, "b".into()).await.unwrap();
        create(&db, "a".into()).await.unwrap();
        assert!(matches!(
            create(&db, "a".into()).await,
            Err(TagError::LabelTaken)
        ));
        assert!(matches!(
            rename(&db, b.id, "a".into()).await,
            Err(TagError::LabelTaken)
        ));
        assert_eq!(rename(&db, b.id, "c".into()).await.unwrap().label, "c");
        assert!(matches!(
            rename(&db, 999, "x".into()).await,
            Err(TagError::NotFound)
        ));
        let labels: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.label)
            .collect();
        assert_eq!(labels, ["a", "c"]);

        delete(&db, b.id).await.unwrap();
        assert!(matches!(delete(&db, b.id).await, Err(TagError::NotFound)));
    }

    #[tokio::test]
    async fn a_tag_in_use_is_not_deleted() {
        let (db, _dir) = temp_db().await;
        let tag = create(&db, "4k".into()).await.unwrap();
        let root = root_folders::ActiveModel {
            path: Set("/m".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let movie = movies::ActiveModel {
            tmdb_id: Set(1),
            title: Set("M".into()),
            sort_title: Set("m".into()),
            year: Set(2020),
            status: Set("released".into()),
            root_folder_id: Set(root.id),
            folder_name: Set("M (2020)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        movie_tags::ActiveModel {
            movie_id: Set(movie.id),
            tag_id: Set(tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(matches!(delete(&db, tag.id).await, Err(TagError::InUse)));
        assert!(
            movie_tags::Entity::find()
                .filter(movie_tags::Column::TagId.eq(tag.id))
                .one(&db)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_tag_in_use_by_a_show_indexer_or_client_is_not_deleted() {
        use sea_orm::ModelTrait as _;

        let (db, _dir) = temp_db().await;
        let root = root_folders::ActiveModel {
            path: Set("/m".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;

        let show_tag = create(&db, "show-tag".into()).await.unwrap();
        let show = shows::ActiveModel {
            tmdb_id: Set(Some(1)),
            metadata_provider: Set("tmdb".into()),
            title: Set("S".into()),
            sort_title: Set("s".into()),
            year: Set(2020),
            status: Set("ended".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(root),
            folder_name: Set("S (2020)".into()),
            monitored: Set(true),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let show_link = show_tags::ActiveModel {
            show_id: Set(show.id),
            tag_id: Set(show_tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(matches!(
            delete(&db, show_tag.id).await,
            Err(TagError::InUse)
        ));

        let indexer_tag = create(&db, "indexer-tag".into()).await.unwrap();
        let indexer = indexers::ActiveModel {
            name: Set("I".into()),
            kind: Set("torznab".into()),
            url: Set("http://127.0.0.1:1".into()),
            api_key: Set(String::new()),
            categories: Set(serde_json::json!([])),
            tv_categories: Set(serde_json::json!([])),
            enabled: Set(true),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        indexer_tags::ActiveModel {
            indexer_id: Set(indexer.id),
            tag_id: Set(indexer_tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(matches!(
            delete(&db, indexer_tag.id).await,
            Err(TagError::InUse)
        ));

        let client_tag = create(&db, "client-tag".into()).await.unwrap();
        let client = download_clients::ActiveModel {
            name: Set("C".into()),
            kind: Set("qbittorrent".into()),
            url: Set("http://127.0.0.1:1".into()),
            category: Set("movies".into()),
            priority: Set(1),
            enabled: Set(true),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        download_client_tags::ActiveModel {
            download_client_id: Set(client.id),
            tag_id: Set(client_tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(matches!(
            delete(&db, client_tag.id).await,
            Err(TagError::InUse)
        ));

        // Once no show carries it, the tag can be deleted.
        show_link.delete(&db).await.unwrap();
        delete(&db, show_tag.id).await.unwrap();
    }
}
