//! Indexers and their tags (docs/04-database.md, "Integration tables"). The
//! API key arrives and leaves encrypted: this module never sees plain text.

use std::collections::HashMap;
use std::fmt;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, TransactionTrait,
};

use crate::entities::{indexer_tags, indexers};

/// An indexer with the ids of its tags, sorted.
#[derive(Debug, Clone, PartialEq)]
pub struct Indexer {
    pub model: indexers::Model,
    pub tags: Vec<i32>,
}

/// What a caller sets on an indexer.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub kind: String,
    pub url: String,
    /// The encrypted key, as `secret::encrypt` returns it. Empty means no
    /// key is set yet, as for an indexer imported without one.
    pub api_key: String,
    pub categories: serde_json::Value,
    /// Torznab categories for shows. Empty means not searched for shows.
    pub tv_categories: serde_json::Value,
    pub priority: i32,
    pub use_proxy: bool,
    pub enabled: bool,
    pub tags: Vec<i32>,
}

// Manual `Debug`: the derived one would print the stored API key (ADR 0011).
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("api_key", &crate::secret::REDACTED)
            .field("categories", &self.categories)
            .field("tv_categories", &self.tv_categories)
            .field("priority", &self.priority)
            .field("use_proxy", &self.use_proxy)
            .field("enabled", &self.enabled)
            .field("tags", &self.tags)
            .finish()
    }
}

#[derive(Debug)]
pub enum IndexerError {
    NotFound,
    NameTaken,
    /// A tag id does not exist.
    UnknownTag,
    Db(DbErr),
}

impl From<DbErr> for IndexerError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::UnknownTag,
            _ => Self::Db(error),
        }
    }
}

/// Every indexer, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Indexer>, DbErr> {
    let models = indexers::Entity::find()
        .order_by_asc(indexers::Column::Name)
        .all(db)
        .await?;
    let mut tags: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in indexer_tags::Entity::find()
        .order_by_asc(indexer_tags::Column::TagId)
        .all(db)
        .await?
    {
        tags.entry(link.indexer_id).or_default().push(link.tag_id);
    }
    Ok(models
        .into_iter()
        .map(|model| Indexer {
            tags: tags.remove(&model.id).unwrap_or_default(),
            model,
        })
        .collect())
}

pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<Indexer>, DbErr> {
    let Some(model) = indexers::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    let tags = tags_of(db, id).await?;
    Ok(Some(Indexer { model, tags }))
}

async fn tags_of(db: &DatabaseConnection, id: i32) -> Result<Vec<i32>, DbErr> {
    Ok(indexer_tags::Entity::find()
        .filter(indexer_tags::Column::IndexerId.eq(id))
        .order_by_asc(indexer_tags::Column::TagId)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

async fn set_tags(txn: &DatabaseTransaction, id: i32, tags: &[i32]) -> Result<(), IndexerError> {
    indexer_tags::Entity::delete_many()
        .filter(indexer_tags::Column::IndexerId.eq(id))
        .exec(txn)
        .await?;
    let mut unique = tags.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for tag_id in unique {
        indexer_tags::ActiveModel {
            indexer_id: Set(id),
            tag_id: Set(tag_id),
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

/// Refuses a plain-text key at the write boundary (ADR 0011). An empty key
/// is the unset sentinel for an imported indexer that has no key yet. The
/// error names only the field, never the value.
fn check_api_key(api_key: &str) -> Result<(), DbErr> {
    if api_key.is_empty() || crate::secret::is_ciphertext(api_key) {
        Ok(())
    } else {
        Err(DbErr::Custom("indexer api_key is not encrypted".into()))
    }
}

pub async fn create(db: &DatabaseConnection, values: Values) -> Result<Indexer, IndexerError> {
    check_api_key(&values.api_key)?;
    let txn = db.begin().await?;
    let model = indexers::ActiveModel {
        name: Set(values.name),
        kind: Set(values.kind),
        url: Set(values.url),
        api_key: Set(values.api_key),
        categories: Set(values.categories),
        tv_categories: Set(values.tv_categories),
        priority: Set(values.priority),
        use_proxy: Set(values.use_proxy),
        enabled: Set(values.enabled),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    set_tags(&txn, model.id, &values.tags).await?;
    txn.commit().await?;
    find(db, model.id).await?.ok_or(IndexerError::NotFound)
}

/// Replaces every editable field and the tag set.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<Indexer, IndexerError> {
    check_api_key(&values.api_key)?;
    let txn = db.begin().await?;
    let mut indexer: indexers::ActiveModel = indexers::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(IndexerError::NotFound)?
        .into();
    indexer.name = Set(values.name);
    indexer.kind = Set(values.kind);
    indexer.url = Set(values.url);
    indexer.api_key = Set(values.api_key);
    indexer.categories = Set(values.categories);
    indexer.tv_categories = Set(values.tv_categories);
    indexer.priority = Set(values.priority);
    indexer.use_proxy = Set(values.use_proxy);
    indexer.enabled = Set(values.enabled);
    indexer.update(&txn).await?;
    set_tags(&txn, id, &values.tags).await?;
    txn.commit().await?;
    find(db, id).await?.ok_or(IndexerError::NotFound)
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), IndexerError> {
    if indexers::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(IndexerError::NotFound);
    }
    Ok(())
}

/// Records the newest RSS item an indexer returned (issue #68).
pub async fn set_rss_last_seen(
    db: &DatabaseConnection,
    id: i32,
    guid: &str,
    published_at: Option<&str>,
) -> Result<(), DbErr> {
    let Some(row) = find(db, id).await? else {
        return Ok(());
    };
    let mut active: indexers::ActiveModel = row.model.into();
    active.rss_last_seen_guid = Set(Some(guid.to_owned()));
    active.rss_last_seen_at = Set(published_at.map(str::to_owned));
    active.update(db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::entities::tags;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            kind: "torznab".into(),
            url: "http://indexer.test/api".into(),
            api_key: "v1:needle-1234:y".into(),
            categories: json!([2000]),
            tv_categories: json!([5000]),
            priority: 25,
            use_proxy: true,
            enabled: true,
            tags: vec![],
        }
    }

    async fn tag(db: &DatabaseConnection, label: &str) -> i32 {
        tags::ActiveModel {
            label: Set(label.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let (a, b) = (tag(&db, "a").await, tag(&db, "b").await);

        let mut with_tags = values("Beta");
        with_tags.tags = vec![b, a, a];
        let beta = create(&db, with_tags).await.unwrap();
        assert_eq!(beta.tags, [a, b]);
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(IndexerError::NameTaken)
        ));
        let mut unknown = values("Gamma");
        unknown.tags = vec![999];
        assert!(matches!(
            create(&db, unknown).await,
            Err(IndexerError::UnknownTag)
        ));
        assert!(
            find(&db, beta.model.id).await.unwrap().is_some()
                && list(&db).await.unwrap().len() == 2,
            "a failed create leaves nothing behind"
        );

        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.model.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Beta");
        changed.priority = 10;
        changed.tags = vec![a];
        let updated = update(&db, beta.model.id, changed).await.unwrap();
        assert_eq!((updated.model.priority, updated.tags), (10, vec![a]));
        assert!(matches!(
            update(&db, 999, values("x")).await,
            Err(IndexerError::NotFound)
        ));

        delete(&db, beta.model.id).await.unwrap();
        assert!(matches!(
            delete(&db, beta.model.id).await,
            Err(IndexerError::NotFound)
        ));
        let links = indexer_tags::Entity::find().all(&db).await.unwrap();
        assert!(links.is_empty(), "tag links are deleted with the indexer");
    }

    #[tokio::test]
    async fn plain_text_api_key_is_refused_and_debug_redacts_the_key() {
        let (db, _dir) = temp_db().await;

        let mut plain = values("Plain");
        plain.api_key = "hunter2-plain".into();
        let plain_debug = format!("{plain:?}");
        assert!(!plain_debug.contains("hunter2-plain"), "{plain_debug}");
        assert!(
            plain_debug.contains(crate::secret::REDACTED),
            "{plain_debug}"
        );
        let refused = create(&db, plain).await.unwrap_err();
        assert!(
            !format!("{refused:?}").contains("hunter2-plain"),
            "the error must not carry the value: {refused:?}"
        );
        assert!(
            list(&db).await.unwrap().is_empty(),
            "a refused create leaves nothing behind"
        );

        let created = create(&db, values("Encrypted")).await.unwrap();
        let model_debug = format!("{:?}", created.model);
        assert!(!model_debug.contains("needle-1234"), "{model_debug}");
        assert!(
            model_debug.contains(crate::secret::REDACTED),
            "{model_debug}"
        );

        let mut plain_update = values("Encrypted");
        plain_update.api_key = "hunter2-plain".into();
        assert!(update(&db, created.model.id, plain_update).await.is_err());
        assert_eq!(
            find(&db, created.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .api_key,
            "v1:needle-1234:y",
            "a refused update keeps the stored key"
        );

        // Empty is the unset sentinel for an indexer imported without a key.
        let mut unset = values("Unset");
        unset.api_key = String::new();
        create(&db, unset).await.unwrap();
    }
}
