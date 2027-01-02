//! Indexer sync apps, their tags and the feeds Unseenarr created or took
//! over (docs/04-database.md, issue #733). Secrets arrive encrypted and this
//! module never sees plain text.

use std::collections::HashMap;
use std::fmt;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, TransactionTrait,
};

use crate::entities::{indexer_app_links, indexer_app_tags, indexer_apps};

pub const SYNC_OFF: &str = "off";
pub const SYNC_ADD_REMOVE: &str = "add_remove";
pub const SYNC_FULL: &str = "full";

pub const LINK_CREATED: &str = "created";
pub const LINK_TAKEN_OVER: &str = "taken_over";

/// A remote provider in a companion app. Arrs use a numeric id; Mylar3 and
/// LazyLibrarian use the provider type and display name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteRef {
    pub id: i32,
    pub provider_type: String,
    pub name: String,
}

impl RemoteRef {
    pub fn numeric(id: i32) -> Self {
        Self {
            id,
            provider_type: String::new(),
            name: String::new(),
        }
    }

    pub fn named(provider_type: &str, name: &str) -> Self {
        Self {
            id: 0,
            provider_type: provider_type.to_owned(),
            name: name.to_owned(),
        }
    }

    pub fn of_link(link: &indexer_app_links::Model) -> Self {
        Self {
            id: link.app_indexer_id,
            provider_type: link.app_provider_type.clone(),
            name: link.app_indexer_name.clone(),
        }
    }
}

/// One app entry with the ids of its tags, sorted.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub model: indexer_apps::Model,
    pub tags: Vec<i32>,
}

/// What a caller sets on a new app entry.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub kind: String,
    pub name: String,
    pub url: String,
    /// Encrypted key of the app itself.
    pub api_key: String,
    pub categories: Vec<i32>,
    pub sync_level: String,
    /// Encrypted API key the app uses to call the feeds of this server.
    pub feed_api_key: String,
    pub feed_api_key_id: Option<i32>,
    pub tags: Vec<i32>,
}

impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("api_key", &crate::secret::REDACTED)
            .field("categories", &self.categories)
            .field("sync_level", &self.sync_level)
            .field("feed_api_key", &crate::secret::REDACTED)
            .field("feed_api_key_id", &self.feed_api_key_id)
            .field("tags", &self.tags)
            .finish()
    }
}

#[derive(Debug)]
pub enum AppError {
    NotFound,
    NameTaken,
    /// A tag id does not exist.
    UnknownTag,
    Db(DbErr),
}

impl From<DbErr> for AppError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::UnknownTag,
            _ => Self::Db(error),
        }
    }
}

fn check_encrypted(value: &str, field: &str) -> Result<(), DbErr> {
    if crate::secret::is_ciphertext(value) {
        Ok(())
    } else {
        Err(DbErr::Custom(format!(
            "indexer app {field} is not encrypted"
        )))
    }
}

fn check_secrets(values: &Values) -> Result<(), DbErr> {
    check_encrypted(&values.api_key, "api_key")?;
    check_encrypted(&values.feed_api_key, "feed_api_key")
}

/// Every app, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<App>, DbErr> {
    let models = indexer_apps::Entity::find()
        .order_by_asc(indexer_apps::Column::Name)
        .all(db)
        .await?;
    let mut tags: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in indexer_app_tags::Entity::find()
        .order_by_asc(indexer_app_tags::Column::TagId)
        .all(db)
        .await?
    {
        tags.entry(link.app_id).or_default().push(link.tag_id);
    }
    Ok(models
        .into_iter()
        .map(|model| {
            let tags = tags.remove(&model.id).unwrap_or_default();
            App { model, tags }
        })
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<App>, DbErr> {
    let Some(model) = indexer_apps::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    let tags = tags_of(db, id).await?;
    Ok(Some(App { model, tags }))
}

async fn tags_of(db: &impl ConnectionTrait, id: i32) -> Result<Vec<i32>, DbErr> {
    Ok(indexer_app_tags::Entity::find()
        .filter(indexer_app_tags::Column::AppId.eq(id))
        .order_by_asc(indexer_app_tags::Column::TagId)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

async fn set_tags(txn: &impl ConnectionTrait, id: i32, tags: &[i32]) -> Result<(), AppError> {
    indexer_app_tags::Entity::delete_many()
        .filter(indexer_app_tags::Column::AppId.eq(id))
        .exec(txn)
        .await?;
    let mut unique = tags.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for tag_id in unique {
        indexer_app_tags::ActiveModel {
            app_id: Set(id),
            tag_id: Set(tag_id),
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

pub async fn create(db: &DatabaseConnection, values: Values) -> Result<App, AppError> {
    check_secrets(&values)?;
    let txn = db.begin().await?;
    let now = crate::now();
    let model = indexer_apps::ActiveModel {
        kind: Set(values.kind),
        name: Set(values.name),
        url: Set(values.url),
        api_key: Set(values.api_key),
        categories: Set(serde_json::json!(values.categories)),
        sync_level: Set(values.sync_level),
        feed_api_key: Set(values.feed_api_key),
        feed_api_key_id: Set(values.feed_api_key_id),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&txn)
    .await
    .map_err(AppError::from)?;
    set_tags(&txn, model.id, &values.tags).await?;
    txn.commit().await?;
    find(db, model.id)
        .await?
        .ok_or_else(|| AppError::Db(DbErr::RecordNotFound("indexer app".into())))
}

async fn update_in(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
    clear_links: bool,
) -> Result<App, AppError> {
    check_secrets(&values)?;
    let txn = db.begin().await?;
    let current = indexer_apps::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut row: indexer_apps::ActiveModel = current.into();
    row.kind = Set(values.kind);
    row.name = Set(values.name);
    row.url = Set(values.url);
    row.api_key = Set(values.api_key);
    row.categories = Set(serde_json::json!(values.categories));
    row.sync_level = Set(values.sync_level);
    row.feed_api_key = Set(values.feed_api_key);
    row.feed_api_key_id = Set(values.feed_api_key_id);
    row.updated_at = Set(crate::now());
    row.update(&txn).await.map_err(AppError::from)?;
    set_tags(&txn, id, &values.tags).await?;
    if clear_links {
        indexer_app_links::Entity::delete_many()
            .filter(indexer_app_links::Column::AppId.eq(id))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    find(db, id)
        .await?
        .ok_or_else(|| AppError::Db(DbErr::RecordNotFound("indexer app".into())))
}

pub async fn update(db: &DatabaseConnection, id: i32, values: Values) -> Result<App, AppError> {
    update_in(db, id, values, false).await
}

/// Updates the app and clears its links in the same transaction, for a URL
/// change to another app instance.
pub async fn update_and_clear_links(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<App, AppError> {
    update_in(db, id, values, true).await
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), AppError> {
    delete_and_revoke(db, id, None).await
}

/// Deletes the app and revokes its feed API key in one transaction.
pub async fn delete_and_revoke(
    db: &DatabaseConnection,
    id: i32,
    feed_api_key_id: Option<i32>,
) -> Result<(), AppError> {
    let txn = db.begin().await?;
    if let Some(key_id) = feed_api_key_id {
        crate::api_keys::revoke_in(&txn, key_id).await?;
    }
    let result = indexer_apps::Entity::delete_by_id(id).exec(&txn).await?;
    if result.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    txn.commit().await?;
    Ok(())
}

/// Records the result of a sync run for the app.
pub async fn record_sync(
    db: &DatabaseConnection,
    id: i32,
    status: &str,
    error: Option<&str>,
) -> Result<(), DbErr> {
    indexer_apps::Entity::update_many()
        .col_expr(
            indexer_apps::Column::LastSyncAt,
            sea_orm::sea_query::Expr::value(Some(crate::now())),
        )
        .col_expr(
            indexer_apps::Column::LastSyncStatus,
            sea_orm::sea_query::Expr::value(Some(status.to_owned())),
        )
        .col_expr(
            indexer_apps::Column::LastSyncError,
            sea_orm::sea_query::Expr::value(error.map(str::to_owned)),
        )
        .filter(indexer_apps::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// The links of one app.
pub async fn links_for(
    db: &impl ConnectionTrait,
    app_id: i32,
) -> Result<Vec<indexer_app_links::Model>, DbErr> {
    indexer_app_links::Entity::find()
        .filter(indexer_app_links::Column::AppId.eq(app_id))
        .order_by_asc(indexer_app_links::Column::AppIndexerId)
        .order_by_asc(indexer_app_links::Column::AppProviderType)
        .order_by_asc(indexer_app_links::Column::AppIndexerName)
        .all(db)
        .await
}

/// Inserts or updates the link that says Unseenarr owns `remote` in `app_id`
/// for the local indexer `local_indexer_id` named `local_name`.
pub async fn link_put(
    db: &DatabaseConnection,
    app_id: i32,
    remote: &RemoteRef,
    indexer_id: Option<i32>,
    local_indexer_id: i32,
    local_name: &str,
    source: &str,
) -> Result<(), DbErr> {
    let now = crate::now();
    let txn = db.begin().await?;
    // A local indexer has one feed per app; replace an old remote identity.
    indexer_app_links::Entity::delete_many()
        .filter(indexer_app_links::Column::AppId.eq(app_id))
        .filter(indexer_app_links::Column::LocalIndexerId.eq(local_indexer_id))
        .exec(&txn)
        .await?;
    indexer_app_links::Entity::delete_many()
        .filter(indexer_app_links::Column::AppId.eq(app_id))
        .filter(indexer_app_links::Column::AppIndexerId.eq(remote.id))
        .filter(indexer_app_links::Column::AppProviderType.eq(&remote.provider_type))
        .filter(indexer_app_links::Column::AppIndexerName.eq(&remote.name))
        .exec(&txn)
        .await?;
    indexer_app_links::ActiveModel {
        app_id: Set(app_id),
        app_indexer_id: Set(remote.id),
        app_provider_type: Set(remote.provider_type.clone()),
        app_indexer_name: Set(remote.name.clone()),
        indexer_id: Set(indexer_id),
        local_indexer_id: Set(local_indexer_id),
        local_name: Set(local_name.to_owned()),
        source: Set(source.to_owned()),
        created_at: Set(now.clone()),
        updated_at: Set(now),
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(())
}

/// Drops every link of one app entry, for example when its URL changes to
/// another app instance.
pub async fn clear_links(db: &DatabaseConnection, app_id: i32) -> Result<(), DbErr> {
    indexer_app_links::Entity::delete_many()
        .filter(indexer_app_links::Column::AppId.eq(app_id))
        .exec(db)
        .await?;
    Ok(())
}

pub async fn link_delete(
    db: &DatabaseConnection,
    app_id: i32,
    remote: &RemoteRef,
) -> Result<(), DbErr> {
    indexer_app_links::Entity::delete_many()
        .filter(indexer_app_links::Column::AppId.eq(app_id))
        .filter(indexer_app_links::Column::AppIndexerId.eq(remote.id))
        .filter(indexer_app_links::Column::AppProviderType.eq(&remote.provider_type))
        .filter(indexer_app_links::Column::AppIndexerName.eq(&remote.name))
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    fn values(url: &str) -> Values {
        Values {
            kind: "radarr".to_owned(),
            name: "Radarr".to_owned(),
            url: url.to_owned(),
            api_key: "v1:needle:y".to_owned(),
            categories: vec![2000, 2040],
            sync_level: SYNC_FULL.to_owned(),
            feed_api_key: "v1:feed:y".to_owned(),
            feed_api_key_id: None,
            tags: Vec::new(),
        }
    }

    #[tokio::test]
    async fn creates_lists_updates_and_deletes_an_app() {
        let (db, _dir) = temp_db().await;
        let app = create(&db, values("http://radarr:7878")).await.unwrap();
        assert_eq!(app.model.kind, "radarr");
        assert_eq!(app.model.categories, serde_json::json!([2000, 2040]));
        let listed = list(&db).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].model.id, app.model.id);
        let mut next = values("http://radarr:7879");
        next.sync_level = SYNC_ADD_REMOVE.to_owned();
        let updated = update(&db, app.model.id, next).await.unwrap();
        assert_eq!(updated.model.sync_level, "add_remove");
        record_sync(&db, app.model.id, "ok", None).await.unwrap();
        let stored = find(&db, app.model.id).await.unwrap().unwrap();
        assert_eq!(stored.model.last_sync_status.as_deref(), Some("ok"));
        assert!(stored.model.last_sync_at.is_some());
        delete(&db, app.model.id).await.unwrap();
        assert!(matches!(
            delete(&db, app.model.id).await,
            Err(AppError::NotFound)
        ));
    }

    #[tokio::test]
    async fn clearing_links_and_revoking_the_feed_key_share_the_transaction() {
        let (db, _dir) = temp_db().await;
        crate::testing::insert_user(&db, "u1").await;
        let key = crate::api_keys::create(
            &db,
            "u1",
            "Indexer sync: Radarr",
            "hash-feed",
            "feed",
            &std::collections::BTreeSet::from(["search:run".to_owned()]),
        )
        .await
        .unwrap();
        let app = create(
            &db,
            Values {
                feed_api_key_id: Some(key.id),
                ..values("http://radarr:7878")
            },
        )
        .await
        .unwrap();
        db.execute_unprepared(
            "INSERT INTO indexers (id, name, kind, url, api_key, categories, enabled, created_at) \
             VALUES (5, 'Tracker', 'torznab', 'http://tracker.example', '', '[]', 1, '2026-12-28T00:00:00.000Z')",
        )
        .await
        .unwrap();
        link_put(
            &db,
            app.model.id,
            &RemoteRef::numeric(11),
            Some(5),
            5,
            "Tracker",
            LINK_CREATED,
        )
        .await
        .unwrap();

        let mut invalid = values("http://radarr:7879");
        invalid.name = "Changed".to_owned();
        invalid.tags = vec![9999];
        assert!(matches!(
            update_and_clear_links(&db, app.model.id, invalid).await,
            Err(AppError::UnknownTag)
        ));
        assert_eq!(links_for(&db, app.model.id).await.unwrap().len(), 1);
        let stored = find(&db, app.model.id).await.unwrap().unwrap();
        assert_eq!(stored.model.name, "Radarr");

        let updated = update_and_clear_links(&db, app.model.id, values("http://radarr:7879"))
            .await
            .unwrap();
        assert_eq!(updated.model.url, "http://radarr:7879");
        assert!(links_for(&db, app.model.id).await.unwrap().is_empty());

        assert!(matches!(
            delete_and_revoke(&db, 999_999, Some(key.id)).await,
            Err(AppError::NotFound)
        ));
        assert!(crate::api_keys::find(&db, key.id).await.unwrap().is_some());

        delete_and_revoke(&db, app.model.id, Some(key.id))
            .await
            .unwrap();
        assert!(find(&db, app.model.id).await.unwrap().is_none());
        assert!(crate::api_keys::find(&db, key.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_second_name_is_taken_and_links_track_remote_ids() {
        let (db, _dir) = temp_db().await;
        let app = create(&db, values("http://radarr:7878")).await.unwrap();
        assert!(matches!(
            create(&db, values("http://other:7878")).await,
            Err(AppError::NameTaken)
        ));
        db.execute_unprepared(
            "INSERT INTO indexers (id, name, kind, url, api_key, categories, enabled, created_at) \
             VALUES (5, 'Tracker', 'torznab', 'http://tracker.example', '', '[]', 1, '2026-12-28T00:00:00.000Z')",
        )
        .await
        .unwrap();
        link_put(
            &db,
            app.model.id,
            &RemoteRef::numeric(11),
            Some(5),
            5,
            "Tracker",
            LINK_CREATED,
        )
        .await
        .unwrap();
        link_put(
            &db,
            app.model.id,
            &RemoteRef::numeric(22),
            Some(5),
            5,
            "Tracker",
            LINK_CREATED,
        )
        .await
        .unwrap();
        let links = links_for(&db, app.model.id).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].app_indexer_id, 22);
        link_delete(&db, app.model.id, &RemoteRef::numeric(22))
            .await
            .unwrap();
        assert!(links_for(&db, app.model.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn named_links_use_the_provider_type_and_name_as_their_key() {
        let (db, _dir) = temp_db().await;
        let app = create(&db, values("http://lazy:5299")).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO indexers (id, name, kind, url, api_key, categories, enabled, created_at) \
             VALUES (5, 'Tracker', 'torznab', 'http://tracker.example', '', '[]', 1, '2026-12-28T00:00:00.000Z')",
        )
        .await
        .unwrap();
        link_put(
            &db,
            app.model.id,
            &RemoteRef::named("torznab", "Tracker"),
            Some(5),
            5,
            "Tracker",
            LINK_CREATED,
        )
        .await
        .unwrap();
        link_put(
            &db,
            app.model.id,
            &RemoteRef::named("newznab", "Tracker"),
            Some(5),
            5,
            "Tracker",
            LINK_CREATED,
        )
        .await
        .unwrap();
        let links = links_for(&db, app.model.id).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].app_provider_type, "newznab");
        link_delete(&db, app.model.id, &RemoteRef::named("torznab", "Tracker"))
            .await
            .unwrap();
        assert_eq!(links_for(&db, app.model.id).await.unwrap().len(), 1);
        link_delete(&db, app.model.id, &RemoteRef::named("newznab", "Tracker"))
            .await
            .unwrap();
        assert!(links_for(&db, app.model.id).await.unwrap().is_empty());
    }
}
