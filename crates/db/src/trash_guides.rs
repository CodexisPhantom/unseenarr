//! The local copy of the TRaSH guide data (docs/04-database.md).

use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, TransactionTrait,
};

use crate::entities::trash_guide_items;

/// The media kind of the rows [`find`] reads. Sync stores each item under
/// the kind of the tree it came from: `MOVIE` for the Radarr tree, `SHOW`
/// for the Sonarr tree.
pub const MOVIE: &str = "movie";
pub const SHOW: &str = "show";

/// One guide item as read from the guide.
#[derive(Debug, Clone, PartialEq)]
pub struct Values {
    pub kind: unseenarr_core::trash::Kind,
    /// `movie` or `show`: the guide the item belongs to. The same trash id
    /// may exist once per kind.
    pub media_kind: String,
    pub trash_id: String,
    pub name: String,
    pub description: Option<String>,
    pub trash_url: Option<String>,
    pub data: serde_json::Value,
    pub guide_commit: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

impl Counts {
    pub fn changed(&self) -> bool {
        self.added + self.updated + self.removed > 0
    }
}

pub async fn list(db: &DatabaseConnection) -> Result<Vec<trash_guide_items::Model>, DbErr> {
    trash_guide_items::Entity::find()
        .order_by_asc(trash_guide_items::Column::Kind)
        .order_by_asc(trash_guide_items::Column::Name)
        .all(db)
        .await
}

pub async fn find(
    db: &DatabaseConnection,
    kind: &str,
    trash_id: &str,
) -> Result<Option<trash_guide_items::Model>, DbErr> {
    find_for_kind(db, MOVIE, kind, trash_id).await
}

pub async fn find_for_kind(
    db: &DatabaseConnection,
    media_kind: &str,
    kind: &str,
    trash_id: &str,
) -> Result<Option<trash_guide_items::Model>, DbErr> {
    trash_guide_items::Entity::find()
        .filter(trash_guide_items::Column::MediaKind.eq(media_kind))
        .filter(trash_guide_items::Column::Kind.eq(kind))
        .filter(trash_guide_items::Column::TrashId.eq(trash_id))
        .one(db)
        .await
}

/// Makes the table match `items`: adds new rows, updates changed ones and
/// removes rows the guide dropped, unless they were applied.
pub async fn sync(db: &DatabaseConnection, items: Vec<Values>) -> Result<Counts, DbErr> {
    let txn = db.begin().await?;
    let mut counts = Counts::default();
    let now = crate::now();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut kinds_present: HashSet<String> = HashSet::new();
    for item in items {
        let kind = item.kind.as_str();
        kinds_present.insert(item.media_kind.clone());
        seen.insert((
            item.media_kind.clone(),
            kind.to_owned(),
            item.trash_id.clone(),
        ));
        let existing = trash_guide_items::Entity::find()
            .filter(trash_guide_items::Column::MediaKind.eq(item.media_kind.as_str()))
            .filter(trash_guide_items::Column::Kind.eq(kind))
            .filter(trash_guide_items::Column::TrashId.eq(item.trash_id.as_str()))
            .one(&txn)
            .await?;
        match existing {
            None => {
                trash_guide_items::ActiveModel {
                    kind: Set(kind.to_owned()),
                    media_kind: Set(item.media_kind),
                    trash_id: Set(item.trash_id),
                    name: Set(item.name),
                    description: Set(item.description),
                    trash_url: Set(item.trash_url),
                    data: Set(item.data),
                    guide_commit: Set(item.guide_commit),
                    keep_in_sync: Set(false),
                    updated_at: Set(now.clone()),
                    ..Default::default()
                }
                .insert(&txn)
                .await?;
                counts.added += 1;
            }
            Some(row) => {
                let differs = row.name != item.name
                    || row.description != item.description
                    || row.trash_url != item.trash_url
                    || row.data != item.data;
                if differs {
                    let mut active: trash_guide_items::ActiveModel = row.into();
                    active.name = Set(item.name);
                    active.description = Set(item.description);
                    active.trash_url = Set(item.trash_url);
                    active.data = Set(item.data);
                    active.guide_commit = Set(item.guide_commit);
                    active.updated_at = Set(now.clone());
                    active.update(&txn).await?;
                    counts.updated += 1;
                } else if row.guide_commit != item.guide_commit {
                    let mut active: trash_guide_items::ActiveModel = row.into();
                    active.guide_commit = Set(item.guide_commit);
                    active.update(&txn).await?;
                }
            }
        }
    }
    let stale = trash_guide_items::Entity::find()
        .filter(trash_guide_items::Column::AppliedAt.is_null())
        .all(&txn)
        .await?;
    // A sync of one kind never removes rows of the other kind. An empty
    // sync removes every unapplied row, as before.
    for row in stale {
        let key = (
            row.media_kind.clone(),
            row.kind.clone(),
            row.trash_id.clone(),
        );
        if !seen.contains(&key)
            && (kinds_present.is_empty() || kinds_present.contains(&row.media_kind))
        {
            trash_guide_items::Entity::delete_by_id(row.id)
                .exec(&txn)
                .await?;
            counts.removed += 1;
        }
    }
    txn.commit().await?;
    Ok(counts)
}

pub async fn mark_applied(
    db: &impl ConnectionTrait,
    id: i32,
    keep_in_sync: bool,
    applied_data_hash: &str,
    applied_local: serde_json::Value,
) -> Result<(), DbErr> {
    trash_guide_items::ActiveModel {
        id: Set(id),
        keep_in_sync: Set(keep_in_sync),
        applied_at: Set(Some(crate::now())),
        applied_data_hash: Set(Some(applied_data_hash.to_owned())),
        applied_local: Set(Some(applied_local)),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

pub async fn set_keep_in_sync(
    db: &DatabaseConnection,
    id: i32,
    keep_in_sync: bool,
) -> Result<(), DbErr> {
    trash_guide_items::ActiveModel {
        id: Set(id),
        keep_in_sync: Set(keep_in_sync),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use unseenarr_core::trash::Kind;

    use super::*;
    use crate::testing::temp_db;

    fn value(trash_id: &str, data: serde_json::Value) -> Values {
        Values {
            kind: Kind::CustomFormat,
            media_kind: MOVIE.to_owned(),
            trash_id: trash_id.to_owned(),
            name: trash_id.to_owned(),
            description: None,
            trash_url: None,
            data,
            guide_commit: "c1".to_owned(),
        }
    }

    #[tokio::test]
    async fn sync_adds_then_is_idempotent() {
        let (db, _dir) = temp_db().await;
        let items = vec![
            value("a", serde_json::json!({"v": 1})),
            value("b", serde_json::json!({"v": 1})),
        ];
        let first = sync(&db, items.clone()).await.unwrap();
        assert_eq!(
            first,
            Counts {
                added: 2,
                updated: 0,
                removed: 0
            }
        );
        let second = sync(&db, items).await.unwrap();
        assert!(!second.changed());
        assert_eq!(list(&db).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn sync_updates_changed_data() {
        let (db, _dir) = temp_db().await;
        sync(&db, vec![value("a", serde_json::json!({"v": 1}))])
            .await
            .unwrap();
        let mut next = value("a", serde_json::json!({"v": 2}));
        next.guide_commit = "c2".to_owned();
        let counts = sync(&db, vec![next]).await.unwrap();
        assert_eq!(
            counts,
            Counts {
                added: 0,
                updated: 1,
                removed: 0
            }
        );
        let row = find(&db, "custom_format", "a").await.unwrap().unwrap();
        assert_eq!(row.data, serde_json::json!({"v": 2}));
        assert_eq!(row.guide_commit, "c2");
    }

    #[tokio::test]
    async fn sync_keeps_applied_rows() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            vec![
                value("a", serde_json::json!({})),
                value("b", serde_json::json!({})),
            ],
        )
        .await
        .unwrap();
        let a = find(&db, "custom_format", "a").await.unwrap().unwrap();
        mark_applied(&db, a.id, true, "h", serde_json::json!({}))
            .await
            .unwrap();
        let counts = sync(&db, Vec::new()).await.unwrap();
        assert_eq!(counts.removed, 1);
        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].trash_id, "a");
        assert!(rows[0].keep_in_sync);
        set_keep_in_sync(&db, a.id, false).await.unwrap();
        assert!(!list(&db).await.unwrap()[0].keep_in_sync);
    }
}
